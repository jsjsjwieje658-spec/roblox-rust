// RbxLowSpecCore.swift — thin, fail-closed Swift wrapper over C ABI v1.
//
// Threading: confine each `LowSpecEngine` / `LuauSandbox` instance to one thread
// (normally the main/render driver). Handles are opaque tokens, not pointers.
//
// Buffer rule: stateful calls execute ONCE on the Rust side and cache their JSON on
// the handle; this wrapper always reads the bytes via `rbx_handle_last_json` so a
// short buffer can never advance the simulation twice.

import Foundation
import RbxLowSpecC

public enum RbxCoreError: Error, CustomStringConvertible {
    case abiMismatch(expected: UInt32, actual: UInt32)
    case status(code: Int32, message: String)
    case invalidUTF8
    case invalidJSON(String)

    public var description: String {
        switch self {
        case let .abiMismatch(expected, actual):
            return "RbxLowSpecCore ABI mismatch: host expects \(expected), library exports \(actual)"
        case let .status(code, message):
            return "RbxLowSpecCore status \(code): \(message)"
        case .invalidUTF8:
            return "RbxLowSpecCore returned non-UTF-8 JSON"
        case let .invalidJSON(detail):
            return "RbxLowSpecCore JSON decode failed: \(detail)"
        }
    }
}

@inline(__always)
private func checkABI() throws {
    let actual = rbx_abi_version()
    guard actual == 1 else {
        throw RbxCoreError.abiMismatch(expected: 1, actual: actual)
    }
}

private func globalErrorString() -> String {
    var need = 0
    _ = rbx_global_last_error(nil, 0, &need)
    guard need > 0 else { return "no detail" }
    var buf = [UInt8](repeating: 0, count: need + 1)
    var got = 0
    guard rbx_global_last_error(&buf, buf.count, &got) == RBX_OK else { return "unreadable error" }
    return String(decoding: buf.prefix(got), as: UTF8.self)
}

private func handleErrorString(_ handle: rbx_handle_t) -> String {
    var need = 0
    _ = rbx_last_error(handle, nil, 0, &need)
    guard need > 0 else { return globalErrorString() }
    var buf = [UInt8](repeating: 0, count: need + 1)
    var got = 0
    guard rbx_last_error(handle, &buf, buf.count, &got) == RBX_OK else { return globalErrorString() }
    let text = String(decoding: buf.prefix(got), as: UTF8.self)
    return text.isEmpty ? globalErrorString() : text
}

private func check(_ st: rbx_status_t, handle: rbx_handle_t? = nil) throws {
    guard st != RBX_OK else { return }
    let msg = handle.map(handleErrorString) ?? globalErrorString()
    throw RbxCoreError.status(code: Int32(st.rawValue), message: msg)
}

private func decode<T: Decodable>(_ type: T.Type, from bytes: [UInt8], count: Int) throws -> T {
    let data = Data(bytes.prefix(count))
    do {
        return try JSONDecoder().decode(T.self, from: data)
    } catch {
        throw RbxCoreError.invalidJSON(String(describing: error))
    }
}

/// Pure-query two-call read (safe to repeat: no state is mutated in Rust).
private func readPureJSON<T: Decodable>(
    _ type: T.Type,
    _ call: (UnsafeMutablePointer<UInt8>?, Int, UnsafeMutablePointer<Int>?) -> rbx_status_t
) throws -> T {
    var need = 0
    try check(call(nil, 0, &need))
    if need == 0 { throw RbxCoreError.invalidJSON("empty payload") }
    var buf = [UInt8](repeating: 0, count: need + 1)
    var got = 0
    try check(buf.withUnsafeMutableBufferPointer { ptr in
        call(ptr.baseAddress, ptr.count, &got)
    })
    return try decode(T.self, from: buf, count: got)
}

/// Idempotent read of the result cached by the most recent stateful call on `handle`.
private func readCachedJSON<T: Decodable>(_ type: T.Type, handle: rbx_handle_t) throws -> T {
    try readPureJSON(type) { out, cap, req in
        rbx_handle_last_json(handle, out, cap, req)
    }
}

// MARK: - Codable mirrors of Rust serde payloads

public struct RbxDeviceProfile: Decodable {
    public let id: String
    public let label: String
    public let tier: String
    public let ram_mb: UInt32
    public let cpu_cores: UInt16
    public let gpu_family: String
    public let pvrtc_supported: Bool
    public let etc1_supported: Bool
    public let astc_supported: Bool
    public let bc_supported: Bool
    public let max_texture_dimension: UInt32
    public let recommended_fps: UInt16
    public let thermal_derating_permille: UInt16
}

public struct RbxQualitySettings: Decodable {
    public let level: String
    public let render_scale_permille: UInt16
    public let max_texture_dim: UInt32
    public let prefer_gpu_compressed_textures: Bool
    public let max_uncompressed_rgba_dim: UInt32
    public let shadows: Bool
    public let shadow_distance_studs: UInt16
    public let post_fx: Bool
    public let max_particles: UInt32
    public let max_dynamic_lights: UInt16
    public let draw_distance_studs: UInt32
    public let mesh_lod_bias: UInt8
    public let target_fps: UInt16
    public let task_drain_budget: UInt32
}

public struct RbxFrameStep: Decodable {
    public let frame_index: UInt64
    public let accepted_dt_ns: UInt64
    public let substeps: UInt8
    public let step_ns: UInt64
    public let sim_dt_ns: UInt64
    public let sim_time_ns: UInt64
    public let alpha_permille: UInt16
    public let clamped_ns: UInt64
    public let dropped_ns: UInt64
    public let invalid_input: Bool
}

public struct RbxGovernorDecision: Decodable {
    public let previous: String
    public let pressure: String
    public let escalated: Bool
    public let recovered_one_step: Bool
    public let total_bytes: UInt64
    public let usage_permille: UInt16
    public let over_warn_pools: [String]
    public let over_critical_pools: [String]
    public let good_streak: UInt16
}

public struct RbxQualityChange: Decodable {
    public let from: String
    public let to: String
    public let reason: String
}

public struct RbxTaskId: Decodable {
    public let slot: UInt32
    public let generation: UInt32
}

public struct RbxTaskRun: Decodable {
    public let id: RbxTaskId
    public let phase: String
    public let substep: UInt8
    public let sim_time_ns: UInt64
}

public struct RbxTickOutcome: Decodable {
    public let frame: RbxFrameStep
    public let memory: RbxGovernorDecision
    public let quality_before: RbxQualitySettings
    public let quality_after: RbxQualitySettings
    public let quality_change: RbxQualityChange?
    public let ran_tasks: [RbxTaskRun]
    public let tasks_deferred_by_budget: Int
    public let live_tasks: Int
}

public struct RbxTextureUploadPlan: Decodable {
    public let source_width: UInt32
    public let source_height: UInt32
    public let source_mips: UInt32
    public let route: String
    public let metal_pixel_format: String?
    public let target_max_dim: UInt32
    public let drop_top_mips: UInt8
    public let first_source_mip: UInt32
    public let estimated_gpu_bytes: UInt64?
    public let estimated_rgba8_bytes: UInt64?
    public let bytes_saved_vs_rgba8: UInt64?
    public let reason: String
}

public struct RbxLogLine: Decodable {
    public let level: String
    public let text: String
}

public struct RbxChunkOutcome: Decodable {
    public let name: String
    public let ok: Bool
    public let returned: String?
    public let error: String?
    public let logs: [RbxLogLine]
    public let logs_truncated: Bool
    public let task_errors: [String]
}

public struct RbxTaskStepSummary: Decodable {
    public let ran: Int
    public let finished: Int
    public let waiting: Int
    public let clock_seconds: Double
    public let error_count: Int
    public let new_errors: [String]
    public let logs: [RbxLogLine]
    public let logs_truncated: Bool
}

public struct RbxPoolCounters {
    public var textureBytes: UInt64 = 0
    public var meshBytes: UInt64 = 0
    public var scriptBytes: UInt64 = 0
    public var instanceBytes: UInt64 = 0
    public var instances: UInt32 = 0
    public var externalBytes: UInt64 = 0

    public init() {}

    var cSample: rbx_pool_sample_t {
        rbx_pool_sample_t(
            texture_bytes: textureBytes,
            mesh_bytes: meshBytes,
            script_bytes: scriptBytes,
            instance_bytes: instanceBytes,
            instances: instances,
            _reserved: 0,
            external_bytes: externalBytes
        )
    }
}

// MARK: - Public wrappers

public enum RbxLowSpecCore {
    public static var maxHandles: Int { rbx_max_handle_count() }
    public static var liveHandles: Int { rbx_live_handle_count() }

    public static func describeDevice(machine: String?) throws -> RbxDeviceProfile {
        try checkABI()
        if let machine {
            return try machine.withCString { cstr in
                try readPureJSON(RbxDeviceProfile.self) { out, cap, req in
                    rbx_describe_device(
                        UnsafeRawPointer(cstr).assumingMemoryBound(to: UInt8.self),
                        out, cap, req
                    )
                }
            }
        }
        return try readPureJSON(RbxDeviceProfile.self) { out, cap, req in
            rbx_describe_device(nil, out, cap, req)
        }
    }
}

public final class LowSpecEngine {
    private var handle: rbx_handle_t = 0

    /// `qualityLevel`: 0=ultraLow ... 4=high; nil keeps device baseline.
    public init(machine: String?, qualityLevel: UInt8? = nil) throws {
        try checkABI()
        var obj: [String: Any] = [:]
        if let machine, !machine.isEmpty { obj["machine"] = machine }
        if let qualityLevel { obj["quality_level"] = Int(qualityLevel) }
        let json = try JSONSerialization.data(withJSONObject: obj, options: [.sortedKeys])
        var h: rbx_handle_t = 0
        let st: rbx_status_t = json.withUnsafeBytes { raw in
            rbx_engine_create(raw.bindMemory(to: UInt8.self).baseAddress, raw.count, &h)
        }
        try check(st)
        handle = h
    }

    deinit {
        if handle != 0 { _ = rbx_engine_destroy(handle) }
    }

    /// Applies rank 0..=4 and returns the exact `QualitySettings` now active in Rust
    /// (cached on the handle by `rbx_engine_set_quality`, read without re-mutating state).
    @discardableResult
    public func setQualityLevel(_ rank: UInt8) throws -> RbxQualitySettings {
        try check(rbx_engine_set_quality(handle, rank), handle: handle)
        return try readCachedJSON(RbxQualitySettings.self, handle: handle)
    }

    public func tick(dtSeconds: Double, pools: RbxPoolCounters) throws -> RbxTickOutcome {
        var need = 0
        // Exactly ONE execution; buffer sizing never re-runs the clock/governor.
        try check(rbx_engine_tick(handle, dtSeconds, pools.cSample, nil, 0, &need), handle: handle)
        return try readCachedJSON(RbxTickOutcome.self, handle: handle)
    }

    public func planTexture(headerPrefix: Data, fileSize: UInt64) throws -> RbxTextureUploadPlan {
        try readPureJSON(RbxTextureUploadPlan.self) { out, cap, req in
            headerPrefix.withUnsafeBytes { raw in
                rbx_texture_plan(
                    handle,
                    raw.bindMemory(to: UInt8.self).baseAddress,
                    raw.count,
                    fileSize,
                    out, cap, req
                )
            }
        }
    }
}

public final class LuauSandbox {
    private var handle: rbx_handle_t = 0

    public init(budgetJSON: Data? = nil) throws {
        try checkABI()
        var h: rbx_handle_t = 0
        let st: rbx_status_t
        if let budgetJSON, !budgetJSON.isEmpty {
            st = budgetJSON.withUnsafeBytes { raw in
                rbx_luau_create(raw.bindMemory(to: UInt8.self).baseAddress, raw.count, &h)
            }
        } else {
            st = rbx_luau_create(nil, 0, &h)
        }
        try check(st)
        handle = h
    }

    deinit {
        if handle != 0 { _ = rbx_luau_destroy(handle) }
    }

    /// Script errors (including attempts to reach removed `os`/`io`/`debug` globals)
    /// arrive as `RbxChunkOutcome.ok == false` with transport `RBX_OK`.
    public func run(name: String, source: String) throws -> RbxChunkOutcome {
        let bytes = Array(source.utf8)
        var need = 0
        let st: rbx_status_t = name.withCString { cname in
            bytes.withUnsafeBufferPointer { src in
                rbx_luau_run_chunk(
                    handle,
                    UnsafeRawPointer(cname).assumingMemoryBound(to: UInt8.self),
                    src.baseAddress,
                    src.count,
                    nil, 0, &need
                )
            }
        }
        try check(st, handle: handle)
        return try readCachedJSON(RbxChunkOutcome.self, handle: handle)
    }

    public func stepTasks(dtSeconds: Double) throws -> RbxTaskStepSummary {
        var need = 0
        try check(rbx_luau_step(handle, dtSeconds, nil, 0, &need), handle: handle)
        return try readCachedJSON(RbxTaskStepSummary.self, handle: handle)
    }

    public func reset() throws {
        try check(rbx_luau_reset(handle), handle: handle)
    }
}
