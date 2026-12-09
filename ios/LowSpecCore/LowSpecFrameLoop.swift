// LowSpecFrameLoop.swift — reference UIKit/Metal host driver for 2 GB arm64 devices
// (iPhone 6s / SE1 A9, iPad Air 2 A8X, iPad mini 4 A8).
//
// Responsibilities of the host shell (kept separate from the pure-Rust core):
//   * discover `hw.machine` and `RobloxLib.framework/` inside the app bundle without
//     flattening `content/`, `ExtraContent/`, `ios/`, `ssl/`;
//   * lock presentation to 30 fps on legacy2_gb profiles;
//   * feed real pool counters into `LowSpecEngine.tick`, apply quality changes to
//     `MTKView` drawable size, and evict caches on memory warnings / thermal pressure.
//
// NOT compiled in the Linux sandbox: build & profile on macOS/Xcode + physical device.

import Foundation
import MetalKit
import UIKit

public final class LowSpecFrameLoop: NSObject, MTKViewDelegate {
    public enum HostError: Error {
        case missingMetalDevice
        case missingGameDataRoot(String)
    }

    private let view: MTKView
    private let engine: LowSpecEngine
    private let profile: RbxDeviceProfile
    private let textureCache: LowSpecTextureCache
    private let commandQueue: MTLCommandQueue
    private var pools = RbxPoolCounters()
    private var lastTimestamp: CFTimeInterval?
    private var quality: RbxQualitySettings?
    /// Upper bound (0=ultra_low ... 4=high) tightened by memory warnings / thermal state.
    private var qualityCeiling: UInt8 = 4
    private var observers: [NSObjectProtocol] = []

    /// Original directory layout preserved under `Bundle.main.resourceURL`:
    /// `GameData/RobloxLib.framework/{content,ExtraContent,ios,ssl}`.
    public let gameDataRoot: URL

    public init(view: MTKView, bundle: Bundle = .main) throws {
        guard let device = view.device ?? MTLCreateSystemDefaultDevice(),
              let queue = device.makeCommandQueue() else {
            throw HostError.missingMetalDevice
        }
        view.device = device

        var sys = utsname()
        uname(&sys)
        let machine = withUnsafeBytes(of: &sys.machine) { raw -> String? in
            guard let base = raw.baseAddress?.assumingMemoryBound(to: CChar.self) else { return nil }
            return String(validatingUTF8: base)
        }
        let prof = try RbxLowSpecCore.describeDevice(machine: machine)
        guard let root = bundle.resourceURL?
            .appendingPathComponent("GameData/RobloxLib.framework", isDirectory: true),
            FileManager.default.fileExists(atPath: root.appendingPathComponent("content").path) else {
            throw HostError.missingGameDataRoot("GameData/RobloxLib.framework/content not found in app bundle")
        }

        self.view = view
        self.profile = prof
        self.engine = try LowSpecEngine(machine: machine)
        self.textureCache = LowSpecTextureCache(device: device, queue: queue)
        self.commandQueue = queue
        self.gameDataRoot = root
        super.init()

        view.delegate = self
        view.preferredFramesPerSecond = Int(prof.recommended_fps)
        view.isPaused = false
        view.enableSetNeedsDisplay = false
        view.colorPixelFormat = .bgra8Unorm
        // Keep depth/stencil minimal on 2 GB TBDR GPUs; no MSAA at very_low/ultra_low.
        view.depthStencilPixelFormat = .depth16Unorm
        view.sampleCount = 1
        view.framebufferOnly = true

        let nc = NotificationCenter.default
        observers.append(nc.addObserver(
            forName: UIApplication.didReceiveMemoryWarningNotification,
            object: nil, queue: .main
        ) { [weak self] _ in self?.handleMemoryWarning() })
        observers.append(nc.addObserver(
            forName: ProcessInfo.thermalStateDidChangeNotification,
            object: nil, queue: .main
        ) { [weak self] _ in self?.applyThermalState() })
        applyThermalState()
    }

    deinit {
        let nc = NotificationCenter.default
        for token in observers { nc.removeObserver(token) }
    }

    private func handleMemoryWarning() {
        textureCache.removeAll()
        qualityCeiling = min(qualityCeiling, 1) // cap at very_low after a memory warning
    }

    private static func rank(of level: String) -> UInt8 {
        switch level {
        case "ultra_low": return 0
        case "very_low": return 1
        case "low": return 2
        case "medium": return 3
        default: return 4
        }
    }

    private func applyThermalState() {
        switch ProcessInfo.processInfo.thermalState {
        case .serious:
            qualityCeiling = min(qualityCeiling, 1)
            view.preferredFramesPerSecond = 30
        case .critical:
            qualityCeiling = min(qualityCeiling, 0)
            view.preferredFramesPerSecond = 24
            textureCache.removeAll()
        default:
            break
        }
    }

    private func applyDrawableScale(_ q: RbxQualitySettings) {
        let scale = min(max(Double(q.render_scale_permille) / 1000.0, 0.5), 1.0)
        let boundsPx = view.bounds.size
        let nativeScale = view.contentScaleFactor
        let maxDim = Int(profile.max_texture_dimension)
        let w = min(max(Int((boundsPx.width * nativeScale * scale).rounded()), 1), maxDim)
        let h = min(max(Int((boundsPx.height * nativeScale * scale).rounded()), 1), maxDim)
        let target = CGSize(width: w, height: h)
        if view.drawableSize != target { view.drawableSize = target }
    }

    public func mtkView(_ view: MTKView, drawableSizeWillChange size: CGSize) {
        if let q = quality { applyDrawableScale(q) }
    }

    public func draw(in view: MTKView) {
        let now = CACurrentMediaTime()
        let dt = lastTimestamp.map { max(now - $0, 0) } ?? (1.0 / Double(profile.recommended_fps))
        lastTimestamp = now

        textureCache.advanceFrame()
        pools.textureBytes = textureCache.residentBytes
        // Approximate untracked drawable + depth surfaces; counts against total budget only.
        let colorBpp: UInt64 = 4
        let depthBpp: UInt64 = 2
        pools.externalBytes = UInt64(max(view.drawableSize.width, 1) * max(view.drawableSize.height, 1))
            * (colorBpp + depthBpp) * 2 // front/back estimate

        do {
            var outcome = try engine.tick(dtSeconds: dt, pools: pools)
            if Self.rank(of: outcome.quality_after.level) > qualityCeiling {
                try engine.setQualityLevel(qualityCeiling)
            }
            quality = outcome.quality_after
            applyDrawableScale(outcome.quality_after)
            if outcome.memory.escalated || outcome.memory.pressure == "critical" {
                textureCache.poolLimitBytes = max(textureCache.poolLimitBytes * 3 / 4, 32 * 1024 * 1024)
                if outcome.memory.over_critical_pools.contains("texture") {
                    textureCache.removeAll()
                }
            }
            renderFrame(outcome: &outcome)
        } catch {
            // Fail closed: skip this frame rather than spinning or unwrapping FFI errors.
            NSLog("LowSpecFrameLoop tick skipped: %@", String(describing: error))
        }
    }

    private func renderFrame(outcome: inout RbxTickOutcome) {
        guard let pass = view.currentRenderPassDescriptor,
              let drawable = view.currentDrawable,
              let cmd = textureCacheCommandBuffer() else { return }
        // Replace with your clean-room Metal renderer; `shaders_metal_ios.pack` is NOT used.
        pass.colorAttachments[0].loadAction = .clear
        pass.colorAttachments[0].clearColor = MTLClearColorMake(0.05, 0.06, 0.08, 1.0)
        if let enc = cmd.makeRenderCommandEncoder(descriptor: pass) {
            enc.endEncoding()
        }
        cmd.present(drawable)
        cmd.commit()
        _ = outcome
    }

    private func textureCacheCommandBuffer() -> MTLCommandBuffer? {
        commandQueue.makeCommandBuffer()
    }
}
