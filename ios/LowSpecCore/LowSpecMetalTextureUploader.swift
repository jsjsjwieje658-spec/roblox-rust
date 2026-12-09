// LowSpecMetalTextureUploader.swift — reference Metal upload path driven by
// `rbx_texture_plan` / `TextureUploadPlan`.
//
// Status: REFERENCE HOST SCAFFOLD (requires macOS + Xcode + physical iOS device to
// compile/profile). It never loads `shaders_metal_ios.pack` (proprietary RBXS ABI)
// and never silently expands BCn textures to full-size RGBA8 on 2 GB devices.

import Foundation
import Metal
import RbxLowSpecMetalBridge

public enum TextureUploadError: Error, CustomStringConvertible {
    case unsupportedRoute(String, String)
    case unsupportedPixelFormat(String)
    case hardwareFormatUnsupported(String)
    case malformedKtx(String)
    case poolLimitExceeded(needed: UInt64, limit: UInt64)
    case allocationFailed

    public var description: String {
        switch self {
        case let .unsupportedRoute(route, why):
            return "route \(route) requires offline/transcode step before GPU upload: \(why)"
        case let .unsupportedPixelFormat(fmt):
            return "unmapped Metal pixel format: \(fmt)"
        case let .hardwareFormatUnsupported(fmt):
            return "current MTLDevice does not support \(fmt)"
        case let .malformedKtx(detail):
            return "malformed/unsupported KTX1 payload: \(detail)"
        case let .poolLimitExceeded(needed, limit):
            return "texture pool would exceed limit (needed \(needed) B, limit \(limit) B)"
        case .allocationFailed:
            return "Metal buffer/command allocation failed"
        }
    }
}

/// Optional host-supplied transcoder for BCn -> ASTC/PVRTC or capped RGBA8 produced offline.
public protocol LowSpecTranscodedTextureProvider: AnyObject {
    /// Returns per-mip tightly packed blocks in the plan's target `metal_pixel_format`.
    func transcodedMips(for assetPath: String, plan: RbxTextureUploadPlan) throws -> [Data]?
}

public final class LowSpecTextureCache {
    private struct Entry {
        let texture: MTLTexture
        let bytes: UInt64
        var lastUsedFrame: UInt64
    }

    private let device: MTLDevice
    private let queue: MTLCommandQueue
    private let transcoder: LowSpecTranscodedTextureProvider?
    private var entries: [String: Entry] = [:]
    private var frame: UInt64 = 0
    public private(set) var residentBytes: UInt64 = 0
    public var poolLimitBytes: UInt64

    public init(
        device: MTLDevice,
        queue: MTLCommandQueue,
        poolLimitBytes: UInt64 = 180 * 1024 * 1024, // ~40% of 448 MiB Legacy2Gb managed budget
        transcoder: LowSpecTranscodedTextureProvider? = nil
    ) {
        self.device = device
        self.queue = queue
        self.poolLimitBytes = poolLimitBytes
        self.transcoder = transcoder
    }

    public func advanceFrame() { frame &+= 1 }

    /// Parse KTX1 2D / cube faces starting at `firstMip`, skipping `dropTopMips`.
    /// KTX1 layout: 64-byte header, key/value bytes, then per level:
    /// `uint32 imageSize` + face0 bytes (+ 3-byte cube padding per extra face) + mipPadding.
    private func ktxMipSlices(_ data: Data, dropTopMips: Int) throws -> (faces: Int, mips: [[Data]]) {
        guard data.count >= 64 else { throw TextureUploadError.malformedKtx("header < 64 B") }
        func u32(_ off: Int) -> UInt32 {
            UInt32(data[off]) | (UInt32(data[off + 1]) << 8) |
                (UInt32(data[off + 2]) << 16) | (UInt32(data[off + 3]) << 24)
        }
        guard u32(12) == 0x0403_0201 else {
            throw TextureUploadError.malformedKtx("only little-endian KTX1 supported")
        }
        let arrayElems = Int(u32(48))
        let faces = Int(u32(52))
        let mipCount = max(Int(u32(56)), 1)
        let kvBytes = Int(u32(60))
        guard arrayElems <= 1, faces == 1 || faces == 6 else {
            throw TextureUploadError.malformedKtx("texture arrays or faces=\(faces) unsupported")
        }
        var cursor = 64 + kvBytes
        var out: [[Data]] = []
        for level in 0..<mipCount {
            guard cursor + 4 <= data.count else { throw TextureUploadError.malformedKtx("truncated mip \(level) size") }
            let faceBytes = Int(u32(cursor))
            cursor += 4
            var faceDatas: [Data] = []
            for _ in 0..<faces {
                guard faceBytes >= 0, cursor + faceBytes <= data.count else {
                    throw TextureUploadError.malformedKtx("truncated face in mip \(level)")
                }
                faceDatas.append(data.subdata(in: cursor..<(cursor + faceBytes)))
                cursor += faceBytes
                if faces == 6 {
                    cursor += (4 - (faceBytes & 3)) & 3
                }
            }
            if level >= dropTopMips { out.append(faceDatas) }
            cursor += (4 - (faceBytes & 3)) & 3
        }
        guard !out.isEmpty else { throw TextureUploadError.malformedKtx("all mips dropped") }
        return (faces, out)
    }

    /// Resolves plan format names + checks GPU family support via `RbxMetalFormats.m`
    /// (compile-checked against `<Metal/MTLPixelFormat.h>`, independent of Swift enum renames).
    private func resolveFormat(_ name: String) throws -> RbxMetalFormatInfo {
        var info = RbxMetalFormatInfo()
        guard RbxResolveMetalFormatInfo(name, &info), info.pixel_format != .invalid else {
            throw TextureUploadError.unsupportedPixelFormat(name)
        }
        guard RbxDeviceSupportsMetalFormat(device, &info) else {
            throw TextureUploadError.hardwareFormatUnsupported(name)
        }
        return info
    }

    private struct BlockGeometry {
        let rowBytes: Int
        let rows: Int
        let isCompressed: Bool
    }

    private static func ceilDiv(_ value: Int, _ divisor: Int) -> Int {
        (value + divisor - 1) / divisor
    }

    private func blockGeometry(
        info: RbxMetalFormatInfo,
        width: Int,
        height: Int
    ) throws -> BlockGeometry {
        let blockBytes = Int(info.bytes_per_block)
        let blockW = max(Int(info.block_width), 1)
        let blockH = max(Int(info.block_height), 1)
        guard blockBytes > 0 else { throw TextureUploadError.unsupportedPixelFormat("zero block size") }
        switch info.family {
        case .uncompressed:
            return BlockGeometry(rowBytes: width * blockBytes, rows: height, isCompressed: false)
        case .pvrtc2, .pvrtc4:
            // IMG PVRTC requires at least a 2x2 block span (16x8 texels @2bpp, 8x8 @4bpp).
            let cols = max(Self.ceilDiv(width, blockW), 2)
            let rows = max(Self.ceilDiv(height, blockH), 2)
            return BlockGeometry(rowBytes: cols * blockBytes, rows: rows, isCompressed: true)
        case .etc2, .eacRgba8, .astc:
            let cols = Self.ceilDiv(width, blockW)
            let rows = Self.ceilDiv(height, blockH)
            return BlockGeometry(rowBytes: cols * blockBytes, rows: rows, isCompressed: true)
        @unknown default:
            throw TextureUploadError.unsupportedPixelFormat("unknown RbxMetalFormatFamily \(info.family.rawValue)")
        }
    }

    private func evictIfNeeded(incoming: UInt64) throws {
        guard incoming <= poolLimitBytes else {
            throw TextureUploadError.poolLimitExceeded(needed: incoming, limit: poolLimitBytes)
        }
        // Subtraction form avoids UInt64 addition overflow (incoming <= poolLimitBytes above).
        while residentBytes > poolLimitBytes - incoming {
            guard let victim = entries.min(by: { $0.value.lastUsedFrame < $1.value.lastUsedFrame }) else {
                let (needed, overflow) = residentBytes.addingReportingOverflow(incoming)
                throw TextureUploadError.poolLimitExceeded(
                    needed: overflow ? .max : needed, limit: poolLimitBytes
                )
            }
            residentBytes -= min(residentBytes, victim.value.bytes)
            entries.removeValue(forKey: victim.key)
        }
    }

    public func removeAll() {
        entries.removeAll(keepingCapacity: false)
        residentBytes = 0
    }

    /// Upload a texture using a Rust `TextureUploadPlan`. Native KTX1 PVRTC/ETC1->ETC2 paths
    /// upload compressed blocks directly; DDS BCn must come from an offline transcoder.
    public func texture(
        key: String,
        bytes: Data,
        isKtx: Bool,
        plan: RbxTextureUploadPlan
    ) throws -> MTLTexture {
        if let hit = entries[key] {
            entries[key]?.lastUsedFrame = frame
            return hit.texture
        }
        guard plan.route != "reject_too_large_uncompressed" else {
            throw TextureUploadError.unsupportedRoute(plan.route, plan.reason)
        }
        guard let fmtName = plan.metal_pixel_format else {
            throw TextureUploadError.unsupportedRoute(plan.route, plan.reason)
        }
        let fmtInfo = try resolveFormat(fmtName)
        let drop = max(Int(plan.drop_top_mips), Int(plan.first_source_mip))
        let baseW = max(Int(plan.source_width) >> drop, 1)
        let baseH = max(Int(plan.source_height) >> drop, 1)
        if fmtInfo.family == .pvrtc2 || fmtInfo.family == .pvrtc4 {
            // Fail fast before allocating staging buffers: iOS PVRTC is square POT only.
            let isPOT = (baseW & (baseW - 1)) == 0
            guard baseW == baseH, isPOT else {
                throw TextureUploadError.malformedKtx("iOS PVRTC requires square power-of-two base level")
            }
        }

        let faces: Int
        let mips: [[Data]]
        if plan.route == "transcode_to_pvrtc_or_astc" || plan.route == "expand_uncompressed_capped" {
            guard let custom = try transcoder?.transcodedMips(for: key, plan: plan), !custom.isEmpty else {
                throw TextureUploadError.unsupportedRoute(plan.route, plan.reason)
            }
            faces = 1
            mips = custom.map { [$0] }
        } else {
            guard isKtx else {
                throw TextureUploadError.unsupportedRoute(plan.route, "non-KTX input needs offline transcode")
            }
            let parsed = try ktxMipSlices(bytes, dropTopMips: drop)
            faces = parsed.faces
            mips = parsed.mips
        }

        var w = baseW
        var h = baseH
        var totalUploadBytes = 0
        var staging: [(buffer: MTLBuffer, slices: [(offset: Int, rowBytes: Int, sliceBytes: Int, w: Int, h: Int)])] = []

        for levelMips in mips {
            let g = try blockGeometry(info: fmtInfo, width: w, height: h)
            var levelOffsets: [(offset: Int, rowBytes: Int, sliceBytes: Int, w: Int, h: Int)] = []
            var running = 0
            for face in levelMips {
                // Apple Metal buffer->texture blits require 256-byte row alignment for
                // uncompressed rows and block-multiple rows for compressed formats.
                let alignedRow = g.isCompressed ? g.rowBytes : ((g.rowBytes + 255) & ~255)
                let sliceBytes = alignedRow * g.rows
                guard face.count >= g.rowBytes * g.rows else {
                    throw TextureUploadError.malformedKtx("mip smaller than block geometry")
                }
                running = (running + 63) & ~63
                levelOffsets.append((running, alignedRow, sliceBytes, w, h))
                running += sliceBytes
            }
            guard let buf = device.makeBuffer(length: max(running, 1), options: .storageModeShared) else {
                throw TextureUploadError.allocationFailed
            }
            let dst = buf.contents()
            for (faceIdx, off) in levelOffsets.enumerated() {
                let src = levelMips[faceIdx]
                src.withUnsafeBytes { raw in
                    guard let base = raw.baseAddress else { return }
                    for row in 0..<g.rows {
                        memcpy(
                            dst.advanced(by: off.offset + row * off.rowBytes),
                            base.advanced(by: row * g.rowBytes),
                            g.rowBytes
                        )
                    }
                }
            }
            totalUploadBytes += running
            staging.append((buf, levelOffsets))
            w = max(w / 2, 1)
            h = max(h / 2, 1)
        }

        let gpuBytes = plan.estimated_gpu_bytes ?? UInt64(totalUploadBytes)
        try evictIfNeeded(incoming: gpuBytes)

        let desc = MTLTextureDescriptor()
        desc.textureType = faces == 6 ? .typeCube : .type2D
        desc.pixelFormat = fmtInfo.pixel_format
        desc.width = baseW
        desc.height = baseH
        desc.mipmapLevelCount = staging.count
        desc.arrayLength = 1
        desc.usage = .shaderRead
        desc.storageMode = .private
        guard let tex = device.makeTexture(descriptor: desc),
              let cmd = queue.makeCommandBuffer(),
              let blit = cmd.makeBlitCommandEncoder() else {
            throw TextureUploadError.allocationFailed
        }
        for (level, stage) in staging.enumerated() {
            for (slice, off) in stage.slices.enumerated() {
                blit.copy(
                    from: stage.buffer,
                    sourceOffset: off.offset,
                    sourceBytesPerRow: off.rowBytes,
                    sourceBytesPerImage: off.sliceBytes,
                    // sourceSize is in logical pixels; Metal derives block counts from fmt + rowBytes.
                    sourceSize: MTLSize(width: off.w, height: off.h, depth: 1),
                    to: tex,
                    destinationSlice: slice,
                    destinationLevel: level,
                    destinationOrigin: MTLOrigin(x: 0, y: 0, z: 0)
                )
            }
        }
        blit.endEncoding()
        cmd.commit()
        entries[key] = Entry(texture: tex, bytes: gpuBytes, lastUsedFrame: frame)
        residentBytes += gpuBytes
        return tex
    }
}
