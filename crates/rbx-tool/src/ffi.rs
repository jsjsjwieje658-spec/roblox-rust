//! C ABI for embedding the low-spec runtime in an iOS (Swift/ObjC) host.
//!
//! Design rules:
//! - Opaque objects are referenced by monotonically allocated `u64` handles in a
//!   process-wide table, never raw heap pointers: stale/double-freed/garbage
//!   handles from the host return `RbxStatus::InvalidHandle` instead of UB.
//! - Every entry point is wrapped in `catch_unwind`; panics never cross the FFI.
//! - Variable-length outputs use `(buf, cap, out_required)`: if `buf` is null or
//!   `cap < required`, the function writes `required` (excluding NUL) and returns
//!   `BufferTooSmall` (or `Ok` when `buf` is null for size probing).
//! - All JSON payloads are UTF-8 without interior NUL bytes.

use std::collections::BTreeMap;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use rbx_ipa::parse_texture_header;
use rbx_place::plan_texture_upload;
use rbx_runtime::{
    DeviceProfile, LowSpecRuntime, LuauBudget, LuauRuntime, MemorySample, PoolUsage, QualityLevel,
};
use serde::Deserialize;

pub const RBX_ABI_VERSION: u32 = 1;
/// Hard ceiling on simultaneously live engine + Luau handles per process.
pub const RBX_MAX_HANDLES: usize = 4096;
const MAX_INPUT_JSON: usize = 64 * 1024;
const MAX_LUAU_SOURCE: usize = 256 * 1024;
const MAX_HEADER_BYTES: usize = 64 * 1024;
const MAX_CACHED_JSON: usize = 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum RbxStatus {
    Ok = 0,
    InvalidArgument = 1,
    BufferTooSmall = 2,
    InvalidHandle = 3,
    LimitExceeded = 4,
    DecodeError = 5,
    RuntimeError = 6,
    PanicContained = 7,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct RbxPoolSample {
    pub texture_bytes: u64,
    pub mesh_bytes: u64,
    pub script_bytes: u64,
    pub instance_bytes: u64,
    pub instances: u32,
    pub _reserved: u32,
    pub external_bytes: u64,
}

enum Entry {
    Engine {
        rt: Box<LowSpecRuntime>,
        last_error: Option<String>,
        last_json: Vec<u8>,
    },
    Luau {
        vm: LuauRuntime,
        last_error: Option<String>,
        last_json: Vec<u8>,
    },
}

impl Entry {
    fn error(&self) -> Option<&str> {
        match self {
            Entry::Engine { last_error, .. } | Entry::Luau { last_error, .. } => {
                last_error.as_deref()
            }
        }
    }

    fn last_json(&self) -> &[u8] {
        match self {
            Entry::Engine { last_json, .. } | Entry::Luau { last_json, .. } => last_json,
        }
    }
}

/// Serialize once, cache on the handle (so `rbx_handle_last_json` is idempotent),
/// and copy to caller buffer. A `BufferTooSmall` result never repeats the tick/chunk.
fn write_json_cached<T: serde::Serialize>(
    value: &T,
    cache: &mut Vec<u8>,
    out: *mut u8,
    cap: usize,
    out_required: *mut usize,
) -> RbxStatus {
    let bytes = match serde_json::to_vec(value) {
        Ok(v) => v,
        Err(e) => {
            set_global_error(e.to_string());
            return RbxStatus::RuntimeError;
        }
    };
    if bytes.len() > MAX_CACHED_JSON {
        cache.clear();
        set_global_error("result JSON exceeds 1 MiB cache cap");
        return RbxStatus::LimitExceeded;
    }
    *cache = bytes;
    write_out(cache, out, cap, out_required)
}

struct Registry {
    next: AtomicU64,
    map: Mutex<BTreeMap<u64, Entry>>,
    last_global_error: Mutex<Option<String>>,
}

static REGISTRY: OnceLock<Registry> = OnceLock::new();

fn registry() -> &'static Registry {
    REGISTRY.get_or_init(|| Registry {
        // Odd non-zero start makes accidental 0 / small-int handles impossible.
        next: AtomicU64::new(0x5242_5800_0000_0001),
        map: Mutex::new(BTreeMap::new()),
        last_global_error: Mutex::new(None),
    })
}

fn set_global_error(msg: impl Into<String>) {
    if let Ok(mut g) = registry().last_global_error.lock() {
        *g = Some(msg.into().chars().take(512).collect());
    }
}

fn insert_entry(entry: Entry) -> Result<u64, RbxStatus> {
    insert_entry_capped(entry, RBX_MAX_HANDLES)
}

fn insert_entry_capped(entry: Entry, cap: usize) -> Result<u64, RbxStatus> {
    let reg = registry();
    let mut m = reg.map.lock().map_err(|_| {
        set_global_error("handle registry lock poisoned");
        RbxStatus::RuntimeError
    })?;
    if m.len() >= cap {
        set_global_error(format!(
            "handle table full (cap {cap}); destroy unused handles first"
        ));
        return Err(RbxStatus::LimitExceeded);
    }
    let id = reg.next.fetch_add(2, Ordering::Relaxed);
    m.insert(id, entry);
    Ok(id)
}

fn remove_entry(id: u64) -> bool {
    registry()
        .map
        .lock()
        .map(|mut m| m.remove(&id).is_some())
        .unwrap_or(false)
}

/// Copy UTF-8 into caller buffer; always NUL-terminates when `cap > required` fits.
/// Returns required byte length (without NUL) via `out_required`.
fn write_out(bytes: &[u8], out: *mut u8, cap: usize, out_required: *mut usize) -> RbxStatus {
    if !out_required.is_null() {
        // SAFETY: caller guarantees `out_required` is null or valid for `usize`.
        unsafe { *out_required = bytes.len() };
    }
    if out.is_null() {
        return RbxStatus::Ok;
    }
    if cap < bytes.len().saturating_add(1) {
        if cap > 0 {
            // SAFETY: `out` non-null with capacity `cap >= 1` per C contract.
            unsafe { *out = 0 };
        }
        return RbxStatus::BufferTooSmall;
    }
    // SAFETY: `out` valid for `cap >= bytes.len() + 1`; source does not overlap caller buffer.
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), out, bytes.len());
        *out.add(bytes.len()) = 0;
    }
    RbxStatus::Ok
}

fn write_json<T: serde::Serialize>(
    value: &T,
    out: *mut u8,
    cap: usize,
    out_required: *mut usize,
) -> RbxStatus {
    match serde_json::to_vec(value) {
        Ok(v) => write_out(&v, out, cap, out_required),
        Err(e) => {
            set_global_error(e.to_string());
            RbxStatus::RuntimeError
        }
    }
}

/// Read an optional NUL-terminated C string, bounded by `max_bytes`.
///
/// # Safety
/// `ptr` must be null or point to a readable NUL-terminated string within `max_bytes + 1` bytes.
unsafe fn read_cstr(ptr: *const u8, max_bytes: usize) -> Result<String, RbxStatus> {
    if ptr.is_null() {
        return Err(RbxStatus::InvalidArgument);
    }
    let mut len = 0usize;
    while len < max_bytes {
        // SAFETY: bounded scan of caller-provided C string per function contract.
        let b = unsafe { *ptr.add(len) };
        if b == 0 {
            // SAFETY: `len` bytes before NUL were checked readable.
            let slice = unsafe { std::slice::from_raw_parts(ptr, len) };
            return std::str::from_utf8(slice)
                .map(str::to_owned)
                .map_err(|_| RbxStatus::InvalidArgument);
        }
        len += 1;
    }
    Err(RbxStatus::LimitExceeded)
}

/// # Safety
/// `(ptr, len)` must be null/0 or a readable slice of `len` bytes.
unsafe fn read_bytes<'a>(ptr: *const u8, len: usize, max: usize) -> Result<&'a [u8], RbxStatus> {
    if len == 0 {
        return Ok(&[]);
    }
    if ptr.is_null() {
        return Err(RbxStatus::InvalidArgument);
    }
    if len > max {
        return Err(RbxStatus::LimitExceeded);
    }
    // SAFETY: validated non-null and len <= max; caller keeps memory alive for this call,
    // and no reference escapes into the registry.
    Ok(unsafe { std::slice::from_raw_parts(ptr, len) })
}

fn guard(f: impl FnOnce() -> RbxStatus) -> RbxStatus {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(code) => code,
        Err(_) => {
            set_global_error("Rust panic contained at FFI boundary");
            RbxStatus::PanicContained
        }
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct EngineConfigJson {
    machine: Option<String>,
    preset: Option<String>,
    quality_level: Option<u8>,
    total_ram_mb: Option<u32>,
}

fn device_from_config(cfg: &EngineConfigJson) -> Result<DeviceProfile, String> {
    let mut dev = if let Some(p) = cfg.preset.as_deref() {
        crate::cli::resolve_device(Some(p))?
    } else if let Some(m) = cfg.machine.as_deref() {
        DeviceProfile::from_ios_machine(m)
    } else {
        DeviceProfile::iphone_6s()
    };
    if let Some(mb) = cfg.total_ram_mb {
        if mb > 0 && mb < dev.ram_mb {
            dev.ram_mb = mb;
        }
    }
    Ok(dev)
}

#[no_mangle]
pub extern "C" fn rbx_abi_version() -> u32 {
    RBX_ABI_VERSION
}

/// Maximum simultaneous live handles allowed (`RBX_MAX_HANDLES`).
#[no_mangle]
pub extern "C" fn rbx_max_handle_count() -> usize {
    RBX_MAX_HANDLES
}

/// Number of currently live handles in this process (for diagnostics/leak checks).
#[no_mangle]
pub extern "C" fn rbx_live_handle_count() -> usize {
    registry().map.lock().map(|m| m.len()).unwrap_or(0)
}

/// # Safety
/// `out_required` must be null or valid for writing one `usize`.
#[no_mangle]
pub unsafe extern "C" fn rbx_global_last_error(
    out: *mut u8,
    cap: usize,
    out_required: *mut usize,
) -> RbxStatus {
    guard(|| {
        let msg = registry()
            .last_global_error
            .lock()
            .ok()
            .and_then(|g| g.clone())
            .unwrap_or_default();
        write_out(msg.as_bytes(), out, cap, out_required)
    })
}

/// # Safety
/// `handle` is looked up by value; `out`/`out_required` follow the buffer contract.
#[no_mangle]
pub unsafe extern "C" fn rbx_last_error(
    handle: u64,
    out: *mut u8,
    cap: usize,
    out_required: *mut usize,
) -> RbxStatus {
    guard(|| {
        let Ok(m) = registry().map.lock() else {
            return RbxStatus::RuntimeError;
        };
        let Some(e) = m.get(&handle) else {
            return RbxStatus::InvalidHandle;
        };
        write_out(e.error().unwrap_or("").as_bytes(), out, cap, out_required)
    })
}

/// Idempotently read the most recent `rbx_engine_tick` / `rbx_engine_set_quality` /
/// `rbx_luau_run_chunk` / `rbx_luau_step`
/// JSON cached on `handle`. Call this after `BufferTooSmall` (or after a NULL-buffer size probe)
/// so a retry never advances the clock or re-runs a chunk.
///
/// # Safety
/// Output buffer follows `(out, cap, out_required)` contract.
#[no_mangle]
pub unsafe extern "C" fn rbx_handle_last_json(
    handle: u64,
    out: *mut u8,
    cap: usize,
    out_required: *mut usize,
) -> RbxStatus {
    guard(|| {
        let Ok(m) = registry().map.lock() else {
            return RbxStatus::RuntimeError;
        };
        let Some(e) = m.get(&handle) else {
            return RbxStatus::InvalidHandle;
        };
        write_out(e.last_json(), out, cap, out_required)
    })
}

/// Resolve `hw.machine` (e.g. `"iPhone8,4"`) to a device profile + default quality/budgets JSON.
///
/// # Safety
/// `machine` must be null or a readable NUL-terminated UTF-8 string (<= 128 B).
#[no_mangle]
pub unsafe extern "C" fn rbx_describe_device(
    machine: *const u8,
    out: *mut u8,
    cap: usize,
    out_required: *mut usize,
) -> RbxStatus {
    guard(|| {
        let name = match unsafe { read_cstr(machine, 128) } {
            Ok(s) if !s.trim().is_empty() => s,
            Ok(_) => "iphone_6s".into(),
            Err(RbxStatus::InvalidArgument) => "iphone_6s".into(),
            Err(c) => return c,
        };
        let dev = match crate::cli::resolve_device(Some(&name)) {
            Ok(d) => d,
            Err(e) => {
                set_global_error(e);
                return RbxStatus::InvalidArgument;
            }
        };
        let v = serde_json::json!({
            "device": dev,
            "quality": rbx_runtime::QualitySettings::for_device(&dev),
            "memory_budget": rbx_runtime::MemoryBudget::for_device(&dev),
            "luau_budget": LuauBudget::for_device(&dev),
        });
        write_json(&v, out, cap, out_required)
    })
}

/// # Safety
/// `config_json`/`config_len` must describe a readable byte slice (or null/0 for defaults);
/// `out_handle` must be valid for writing one `u64`.
#[no_mangle]
pub unsafe extern "C" fn rbx_engine_create(
    config_json: *const u8,
    config_len: usize,
    out_handle: *mut u64,
) -> RbxStatus {
    guard(|| {
        if out_handle.is_null() {
            return RbxStatus::InvalidArgument;
        }
        let raw = match unsafe { read_bytes(config_json, config_len, MAX_INPUT_JSON) } {
            Ok(r) => r,
            Err(c) => return c,
        };
        let cfg: EngineConfigJson = if raw.is_empty() {
            EngineConfigJson::default()
        } else {
            match serde_json::from_slice(raw) {
                Ok(c) => c,
                Err(e) => {
                    set_global_error(format!("invalid engine config JSON: {e}"));
                    return RbxStatus::InvalidArgument;
                }
            }
        };
        let dev = match device_from_config(&cfg) {
            Ok(d) => d,
            Err(e) => {
                set_global_error(e);
                return RbxStatus::InvalidArgument;
            }
        };
        let mut rt = match LowSpecRuntime::new(dev.clone()) {
            Ok(r) => r,
            Err(e) => {
                set_global_error(e.to_string());
                return RbxStatus::InvalidArgument;
            }
        };
        if let Some(rank) = cfg.quality_level {
            if rank > QualityLevel::High.rank() {
                set_global_error("quality_level must be 0..=4");
                return RbxStatus::InvalidArgument;
            }
            rt.set_quality_level(QualityLevel::from_rank(rank));
        }
        let h = insert_entry(Entry::Engine {
            rt: Box::new(rt),
            last_error: None,
            last_json: Vec::new(),
        });
        let h = match h {
            Ok(h) => h,
            Err(st) => return st,
        };
        // SAFETY: checked non-null above.
        unsafe { *out_handle = h };
        RbxStatus::Ok
    })
}

#[no_mangle]
pub extern "C" fn rbx_engine_destroy(handle: u64) -> RbxStatus {
    guard(|| {
        let matches_engine = registry()
            .map
            .lock()
            .map(|m| matches!(m.get(&handle), Some(Entry::Engine { .. })))
            .unwrap_or(false);
        if matches_engine && remove_entry(handle) {
            RbxStatus::Ok
        } else {
            RbxStatus::InvalidHandle
        }
    })
}

/// # Safety
/// Output buffer pointers follow the standard `(out, cap, out_required)` contract.
#[no_mangle]
pub unsafe extern "C" fn rbx_engine_tick(
    handle: u64,
    dt_seconds: f64,
    sample: RbxPoolSample,
    out: *mut u8,
    cap: usize,
    out_required: *mut usize,
) -> RbxStatus {
    guard(|| {
        let Ok(mut m) = registry().map.lock() else {
            return RbxStatus::RuntimeError;
        };
        let Some(Entry::Engine {
            rt,
            last_error,
            last_json,
        }) = m.get_mut(&handle)
        else {
            return RbxStatus::InvalidHandle;
        };
        if !dt_seconds.is_finite() || dt_seconds < 0.0 {
            *last_error = Some(format!("invalid dt_seconds {dt_seconds}"));
            return RbxStatus::InvalidArgument;
        }
        let mem = MemorySample {
            pools: PoolUsage {
                texture_bytes: sample.texture_bytes,
                mesh_bytes: sample.mesh_bytes,
                script_bytes: sample.script_bytes,
                instance_bytes: sample.instance_bytes,
            },
            instances: sample.instances,
            external_bytes: sample.external_bytes,
        };
        let outcome = rt.tick(dt_seconds, mem);
        *last_error = None;
        write_json_cached(&outcome, last_json, out, cap, out_required)
    })
}

#[no_mangle]
pub extern "C" fn rbx_engine_set_quality(handle: u64, level: u8) -> RbxStatus {
    guard(|| {
        if level > 4 {
            set_global_error("quality level must be in 0..=4".to_owned());
            return RbxStatus::InvalidArgument;
        }
        let Ok(mut m) = registry().map.lock() else {
            return RbxStatus::RuntimeError;
        };
        let Some(Entry::Engine {
            rt,
            last_error,
            last_json,
        }) = m.get_mut(&handle)
        else {
            return RbxStatus::InvalidHandle;
        };
        rt.set_quality_level(QualityLevel::from_rank(level));
        // Cache the exact settings now active so hosts enforcing their own thermal/memory
        // ceiling can read back `QualitySettings` via `rbx_handle_last_json` without guessing.
        let mut needed = 0usize;
        let st = write_json_cached(
            rt.quality(),
            last_json,
            std::ptr::null_mut(),
            0,
            &mut needed,
        );
        if st == RbxStatus::Ok {
            *last_error = None;
        } else {
            *last_error = Some("failed to cache QualitySettings JSON".to_owned());
        }
        st
    })
}

/// Parse a KTX1/DDS header prefix and produce a Metal upload/transcode plan for `handle`'s device.
///
/// # Safety
/// `header`/`header_len` must be a readable prefix (up to 64 KiB); output follows buffer contract.
#[no_mangle]
pub unsafe extern "C" fn rbx_texture_plan(
    handle: u64,
    header: *const u8,
    header_len: usize,
    file_size: u64,
    out: *mut u8,
    cap: usize,
    out_required: *mut usize,
) -> RbxStatus {
    guard(|| {
        let raw = match unsafe { read_bytes(header, header_len, MAX_HEADER_BYTES) } {
            Ok(r) => r,
            Err(c) => return c,
        };
        let Ok(mut m) = registry().map.lock() else {
            return RbxStatus::RuntimeError;
        };
        let Some(Entry::Engine { rt, last_error, .. }) = m.get_mut(&handle) else {
            return RbxStatus::InvalidHandle;
        };
        match parse_texture_header(raw, file_size) {
            Ok(Some(info)) => {
                let plan = plan_texture_upload(&info, rt.device(), rt.quality());
                *last_error = None;
                write_json(&plan, out, cap, out_required)
            }
            Ok(None) => {
                *last_error = Some("not a KTX1 or DDS header".into());
                RbxStatus::DecodeError
            }
            Err(e) => {
                *last_error = Some(e.to_string());
                RbxStatus::DecodeError
            }
        }
    })
}

/// # Safety
/// `budget_json`/`len` readable slice or null/0; `out_handle` valid for `u64`.
#[no_mangle]
pub unsafe extern "C" fn rbx_luau_create(
    budget_json: *const u8,
    len: usize,
    out_handle: *mut u64,
) -> RbxStatus {
    guard(|| {
        if out_handle.is_null() {
            return RbxStatus::InvalidArgument;
        }
        let raw = match unsafe { read_bytes(budget_json, len, MAX_INPUT_JSON) } {
            Ok(r) => r,
            Err(c) => return c,
        };
        let budget: LuauBudget = if raw.is_empty() {
            LuauBudget::for_device(&DeviceProfile::iphone_6s())
        } else {
            match serde_json::from_slice(raw) {
                Ok(b) => b,
                Err(e) => {
                    set_global_error(format!("invalid LuauBudget JSON: {e}"));
                    return RbxStatus::InvalidArgument;
                }
            }
        };
        let vm = match LuauRuntime::new(budget) {
            Ok(v) => v,
            Err(e) => {
                set_global_error(e.to_string());
                return RbxStatus::InvalidArgument;
            }
        };
        let h = insert_entry(Entry::Luau {
            vm,
            last_error: None,
            last_json: Vec::new(),
        });
        let h = match h {
            Ok(h) => h,
            Err(st) => return st,
        };
        // SAFETY: checked non-null above.
        unsafe { *out_handle = h };
        RbxStatus::Ok
    })
}

#[no_mangle]
pub extern "C" fn rbx_luau_destroy(handle: u64) -> RbxStatus {
    guard(|| {
        let is_luau = registry()
            .map
            .lock()
            .map(|m| matches!(m.get(&handle), Some(Entry::Luau { .. })))
            .unwrap_or(false);
        if is_luau && remove_entry(handle) {
            RbxStatus::Ok
        } else {
            RbxStatus::InvalidHandle
        }
    })
}

/// # Safety
/// `name` is null or a NUL-terminated string (<=128 B); `source`/`source_len` is readable UTF-8
/// up to 256 KiB; output follows the buffer contract.
#[no_mangle]
pub unsafe extern "C" fn rbx_luau_run_chunk(
    handle: u64,
    name: *const u8,
    source: *const u8,
    source_len: usize,
    out: *mut u8,
    cap: usize,
    out_required: *mut usize,
) -> RbxStatus {
    guard(|| {
        let raw = match unsafe { read_bytes(source, source_len, MAX_LUAU_SOURCE) } {
            Ok(r) => r,
            Err(c) => return c,
        };
        let Ok(src) = std::str::from_utf8(raw) else {
            return RbxStatus::InvalidArgument;
        };
        let chunk_name = if name.is_null() {
            "ffi_chunk".to_owned()
        } else {
            match unsafe { read_cstr(name, 128) } {
                Ok(n) => n,
                Err(c) => return c,
            }
        };
        let Ok(mut m) = registry().map.lock() else {
            return RbxStatus::RuntimeError;
        };
        let Some(Entry::Luau {
            vm,
            last_error,
            last_json,
        }) = m.get_mut(&handle)
        else {
            return RbxStatus::InvalidHandle;
        };
        match vm.run_chunk(&chunk_name, src) {
            Ok(outcome) => {
                if let Some(err) = &outcome.error {
                    *last_error = Some(err.clone());
                } else {
                    *last_error = None;
                }
                // Script failure is reported inside `ChunkOutcome.ok == false`, not as an FFI transport error.
                write_json_cached(&outcome, last_json, out, cap, out_required)
            }
            Err(e) => {
                *last_error = Some(e.to_string());
                RbxStatus::LimitExceeded
            }
        }
    })
}

/// # Safety
/// Output buffer follows `(out, cap, out_required)` contract.
#[no_mangle]
pub unsafe extern "C" fn rbx_luau_step(
    handle: u64,
    dt_seconds: f64,
    out: *mut u8,
    cap: usize,
    out_required: *mut usize,
) -> RbxStatus {
    guard(|| {
        let Ok(mut m) = registry().map.lock() else {
            return RbxStatus::RuntimeError;
        };
        let Some(Entry::Luau {
            vm,
            last_error,
            last_json,
        }) = m.get_mut(&handle)
        else {
            return RbxStatus::InvalidHandle;
        };
        match vm.step_tasks(dt_seconds) {
            Ok(s) => {
                *last_error = None;
                write_json_cached(&s, last_json, out, cap, out_required)
            }
            Err(e) => {
                *last_error = Some(e.to_string());
                RbxStatus::InvalidArgument
            }
        }
    })
}

#[no_mangle]
pub extern "C" fn rbx_luau_reset(handle: u64) -> RbxStatus {
    guard(|| {
        let Ok(mut m) = registry().map.lock() else {
            return RbxStatus::RuntimeError;
        };
        let Some(Entry::Luau {
            vm,
            last_error,
            last_json,
        }) = m.get_mut(&handle)
        else {
            return RbxStatus::InvalidHandle;
        };
        match vm.reset() {
            Ok(()) => {
                last_json.clear();
                *last_error = None;
                RbxStatus::Ok
            }
            Err(e) => {
                *last_error = Some(e.to_string());
                RbxStatus::RuntimeError
            }
        }
    })
}

#[cfg(test)]
mod handle_cap_tests {
    use super::*;
    use rbx_runtime::DeviceProfile;

    fn dummy_entry() -> Entry {
        Entry::Engine {
            rt: Box::new(LowSpecRuntime::new(DeviceProfile::iphone_6s()).unwrap()),
            last_error: None,
            last_json: Vec::new(),
        }
    }

    #[test]
    fn capped_insert_reports_limit_exceeded_and_recovers_after_destroy() {
        assert_eq!(RBX_MAX_HANDLES, rbx_max_handle_count());
        let live0 = rbx_live_handle_count();
        let h1 = insert_entry_capped(dummy_entry(), live0 + 2).unwrap();
        let h2 = insert_entry_capped(dummy_entry(), live0 + 2).unwrap();
        assert_ne!(h1, h2);
        assert_eq!(
            insert_entry_capped(dummy_entry(), live0 + 2),
            Err(RbxStatus::LimitExceeded)
        );
        let mut need = 0usize;
        let mut buf = [0u8; 128];
        let st = unsafe { rbx_global_last_error(buf.as_mut_ptr(), buf.len(), &mut need) };
        assert_eq!(st, RbxStatus::Ok);
        let msg = std::str::from_utf8(&buf[..need]).unwrap();
        assert!(msg.contains("handle table full"), "{msg}");
        assert!(remove_entry(h1));
        let h3 = insert_entry_capped(dummy_entry(), live0 + 2).unwrap();
        assert!(remove_entry(h2));
        assert!(remove_entry(h3));
        assert_eq!(rbx_live_handle_count(), live0);
    }
}
