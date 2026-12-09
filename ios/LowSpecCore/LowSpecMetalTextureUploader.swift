// LowSpecMetalTextureUploader.swift — reference Metal upload path driven by
// `rbx_texture_plan` / `TextureUploadPlan`.
//
// Status: REFERENCE HOST SCAFFOLD (requires macOS + Xcode + physical iOS device to
// compile/profile). It never loads `shaders_metal_ios.pack` (proprietary RBXS ABI)
// and never silently expands BCn textures to full-size RGBA8 on 2 GB devices.

import Foundation
import Metal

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

    private func metalFormat(_ name: String) throws -> MTLPixelFormat {
        let fmt: MTLPixelFormat
        switch name {
        case "pvrtcRGBA_2BPP": fmt = .pvrtcRGBA_2BPP
        case "pvrtcRGBA_4BPP": fmt = .pvrtcRGBA_4BPP
        case "etc2_rgb8": fmt = .etc2RGB8
        case "etc2_rgb8_srgb": fmt = .etc2RGB8_sRGB
        case "eac_rgba8": fmt = .eacRGBA8
        case "astc_4x4_ldr": fmt = .astc4x4LDR
        case "astc_4x4_srgb": fmt = .astc4x4_sRGB
        case "rgba8Unorm": fmt = .rgba8Unorm
        case "rgba8Unorm_srgb": fmt = .rgba8Unorm_sRGB
        case "bgra8Unorm": fmt = .bgra8Unorm
        case "r8Unorm": fmt = .r8Unorm
        case "rg8Unorm": fmt = .rg8Unorm
        case "r16Unorm": fmt = .r16Unorm
        default: throw TextureUploadError.unsupportedPixelFormat(name)
        }
        let nameIsAstc = name.hasPrefix("astc_")
        let nameIsPvrtc = name.hasPrefix("pvrtc")
        let nameIsEtc = name.hasPrefix("etc2_") || name.hasPrefix("eac_")
        if nameIsAstc && #available(iOS 13.0, *) {
            guard device.supportsFamily(.apple2) else {
                throw TextureUploadError.hardwareFormatUnsupported(name)
            }
        }
        if (nameIsPvrtc || nameIsEtc) && #available(iOS 13.0, *) {
            // Apple-family GPUs expose PVRTC/ETC2; Mac Catalyst / non-Apple families may not.
            if !device.supportsFamily(.apple1) && !device.supportsFamily(.apple2) &&
                !device.supportsFamily(.apple3) && !device.supportsFamily(.apple4) &&
                !device.supportsFamily(.apple5) && !device.supportsFamily(.apple6) &&
                !device.supportsFamily(.apple7) {
                throw TextureUploadError.hardwareFormatUnsupported(name)
            }
        }
        return fmt
    }

    private func blockGeometry(fmt: MTLPixelFormat, width: Int, height: Int) -> (rowBytes: Int, rows: Int, w: Int, h: Int) {
        switch fmt {
        case .pvrtcRGBA_2BPP:
            let bw = max((width + 7) / 8, 2)
            let bh = max((height + 3) / 4, 2)
            return (bw * 8, bh, bw * 8, bh * 4)
        case .pvrtcRGBA_4BPP:
            let bw = max((width + 3) / 4, 2)
            let bh = max((height + 3) / 4, 2)
            return (bw * 8, bh, bw * 4, bh * 4)
        case .etc2RGB8, .etc2RGB8_sRGB:
            let bw = (width + 3) / 4, bh = (height + 3) / 4
            return (bw * 8, bh, bw * 4, bh * 4)
        case .eacRGBA8:
            let bw = (width + 3) / 4, bh = (height + 3) / 4
            return (bw * 16, bh, bw * 4, bh * 4)
        case .astc4x4LDR, .astc4x4_sRGB:
            let bw = (width + 3) / 4, bh = (height + 3) / 4
            return (bw * 16, bh, bw * 4, bh * 4)
        case .r8Unorm:
            return (width, height, width, height)
        case .rg8Unorm:
            return (width * 2, height, width, height)
        case .r16Unorm:
            return (width * 2, height, width, height)
        default:
            return (width * 4, height, width, height)
        }
    }

    private func evictIfNeeded(incoming: UInt64) throws {
        guard incoming <= poolLimitBytes else {
            throw TextureUploadError.poolLimitExceeded(needed: incoming, limit: poolLimitBytes)
        }
        while residentBytes + incoming > poolLimitBytes {
            guard let victim = entries.min(by: { $0.value.lastUsedFrame < $1.value.lastUsedFrame }) else {
                throw TextureUploadError.poolLimitExceeded(
                    needed: residentBytes + incoming, limit: poolLimitBytes
                )
            }
            residentBytes -= victim.value.bytes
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
        let fmt = try metalFormat(fmtName)
        let drop = max(Int(plan.drop_top_mips), Int(plan.first_source_mip))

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

        var w = max(Int(plan.source_width) >> drop, 1)
        var h = max(Int(plan.source_height) >> drop, 1)
        var totalUploadBytes = 0
        var staging: [(buffer: MTLBuffer, slices: [(offset: Int, rowBytes: Int, sliceBytes: Int, w: Int, h: Int, pw: Int, ph: Int)])] = []

        for levelMips in mips {
            var levelOffsets: [(offset: Int, rowBytes: Int, sliceBytes: Int, w: Int, h: Int, pw: Int, ph: Int)] = []
            var running = 0
            for face in levelMips {
                let g = blockGeometry(fmt: fmt, width: w, height: h)
                // Apple Metal buffer->texture blits require 256-byte row alignment for
                // uncompressed rows and block-multiple rows for compressed formats.
                let isCompressed: Bool
                switch fmt {
                case .r8Unorm, .rg8Unorm, .r16Unorm, .rgba8Unorm, .rgba8Unorm_sRGB, .bgra8Unorm:
                    isCompressed = false
                default:
                    isCompressed = true
                }
                let alignedRow = isCompressed ? g.rowBytes : ((g.rowBytes + 255) & ~255)
                let sliceBytes = alignedRow * g.rows
                guard face.count >= g.rowBytes * g.rows else {
                    throw TextureUploadError.malformedKtx("mip smaller than block geometry")
                }
                running = (running + 63) & ~63
                levelOffsets.append((running, alignedRow, sliceBytes, w, h, g.w, g.h))
                running += sliceBytes
            }
            guard let buf = device.makeBuffer(length: max(running, 1), options: .storageModeShared) else {
                throw TextureUploadError.allocationFailed
            }
            let dst = buf.contents()
            for (faceIdx, off) in levelOffsets.enumerated() {
                let src = levelMips[faceIdx]
                let rawRow = blockGeometry(fmt: fmt, width: off.w, height: off.h).rowBytes
                src.withUnsafeBytes { raw in
                    guard let base = raw.baseAddress else { return }
                    for row in 0..<(off.sliceBytes / off.rowBytes) {
                        memcpy(
                            dst.advanced(by: off.offset + row * off.rowBytes),
                            base.advanced(by: row * rawRow),
                            rawRow
                        )
                    }
                }
            }
            totalUploadBytes += running
            staging.append((buf, levelOffsets))
            w = max(w / 2, 1)
            h = max(h / 2, 1)
        }

        if (fmt == .pvrtcRGBA_2BPP || fmt == .pvrtcRGBA_4BPP) {
            let baseW = max(Int(plan.source_width) >> drop, 1)
            let baseH = max(Int(plan.source_height) >> drop, 1)
            let isPOT = baseW > 0 && (baseW & (baseW - 1)) == 0
            guard baseW == baseH && isPOT else {
                throw TextureUploadError.malformedKtx("iOS PVRTC requires square power-of-two base level")
            }
        }
        let gpuBytes = plan.estimated_gpu_bytes ?? UInt64(totalUploadBytes)
        try evictIfNeeded(incoming: gpuBytes)

        let desc = MTLTextureDescriptor()
        desc.textureType = faces == 6 ? .typeCube : .type2D
        desc.pixelFormat = fmt
        desc.width = max(Int(plan.source_width) >> drop, 1)
        desc.height = max(Int(plan.source_height) >> drop, 1)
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
