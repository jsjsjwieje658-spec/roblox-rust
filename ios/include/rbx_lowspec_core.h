/*
 * rbx_lowspec_core.h — C ABI v1 for the Rust low-spec runtime toolkit.
 *
 * Buffer contract (all JSON / error outputs):
 *   - For pure queries (rbx_describe_device, rbx_handle_last_json, rbx_*last_error):
 *     call with out == NULL, cap == 0, &required to query length, then call again
 *     with required + 1 bytes.
 *   - For stateful calls (rbx_engine_tick, rbx_luau_run_chunk, rbx_luau_step):
 *     each call executes ONCE and caches its JSON on the handle. After a NULL probe
 *     or RBX_BUFFER_TOO_SMALL, read the cached bytes with `rbx_handle_last_json`
 *     instead of calling the stateful function again (which would advance time).
 *   - On success, bytes are UTF-8 (no interior NUL) followed by a trailing NUL.
 *   - If cap < required + 1, returns RBX_BUFFER_TOO_SMALL, sets *out_required,
 *     and writes out[0] = '\0' when cap > 0.
 *
 * Handle contract:
 *   - Handles are opaque non-zero uint64_t tokens, NOT pointers.
 *   - Unknown, wrong-kind, or already-destroyed handles return RBX_INVALID_HANDLE.
 *   - Destroy functions release all owned Rust state; no panic crosses the ABI.
 */

#ifndef RBX_LOWSPEC_CORE_H
#define RBX_LOWSPEC_CORE_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef uint64_t rbx_handle_t;

typedef enum rbx_status {
    RBX_OK = 0,
    RBX_INVALID_ARGUMENT = 1,
    RBX_BUFFER_TOO_SMALL = 2,
    RBX_INVALID_HANDLE = 3,
    RBX_LIMIT_EXCEEDED = 4,
    RBX_DECODE_ERROR = 5,
    RBX_RUNTIME_ERROR = 6,
    RBX_PANIC_CONTAINED = 7
} rbx_status_t;

/* Mirrors `RbxPoolSample` (repr(C), 48 bytes, alignment 8). */
typedef struct rbx_pool_sample {
    uint64_t texture_bytes;
    uint64_t mesh_bytes;
    uint64_t script_bytes;
    uint64_t instance_bytes;
    uint32_t instances;
    uint32_t _reserved;
    uint64_t external_bytes;
} rbx_pool_sample_t;

/* Quality levels: 0=ultra_low, 1=very_low, 2=low, 3=medium, 4=high. */
uint32_t rbx_abi_version(void);
/* Hard cap on simultaneous live handles (4096); create returns RBX_LIMIT_EXCEEDED when full. */
size_t rbx_max_handle_count(void);
/* Current live handle count, for host-side leak diagnostics. */
size_t rbx_live_handle_count(void);

rbx_status_t rbx_global_last_error(uint8_t *out, size_t cap, size_t *out_required);
rbx_status_t rbx_last_error(rbx_handle_t handle, uint8_t *out, size_t cap, size_t *out_required);

/* Idempotent read of the last tick / set_quality / run_chunk / step JSON cached on `handle`. */
rbx_status_t rbx_handle_last_json(rbx_handle_t handle, uint8_t *out, size_t cap, size_t *out_required);

/* `machine` may be NULL (defaults to conservative iPhone 6s / SE1 profile). */
rbx_status_t rbx_describe_device(const uint8_t *machine_nul,
                                 uint8_t *out,
                                 size_t cap,
                                 size_t *out_required);

/*
 * config_json (optional): {"machine":"iPhone8,4","preset":"iphone_6s",
 *                          "quality_level":1,"total_ram_mb":2048}
 */
rbx_status_t rbx_engine_create(const uint8_t *config_json,
                               size_t config_len,
                               rbx_handle_t *out_handle);
rbx_status_t rbx_engine_destroy(rbx_handle_t handle);
/* Applies level 0..=4 and caches the resulting `QualitySettings` JSON for `rbx_handle_last_json`. */
rbx_status_t rbx_engine_set_quality(rbx_handle_t handle, uint8_t level);

/* dt_seconds must be finite and >= 0; output is `TickOutcome` JSON. */
rbx_status_t rbx_engine_tick(rbx_handle_t handle,
                             double dt_seconds,
                             rbx_pool_sample_t sample,
                             uint8_t *out,
                             size_t cap,
                             size_t *out_required);

/* `header` is a bounded prefix (<= 64 KiB) of a KTX1 or DDS file; output is `TextureUploadPlan` JSON. */
rbx_status_t rbx_texture_plan(rbx_handle_t engine_handle,
                              const uint8_t *header,
                              size_t header_len,
                              uint64_t file_size,
                              uint8_t *out,
                              size_t cap,
                              size_t *out_required);

/* `budget_json` (optional) matches `LuauBudget` serde fields. */
rbx_status_t rbx_luau_create(const uint8_t *budget_json,
                             size_t len,
                             rbx_handle_t *out_handle);
rbx_status_t rbx_luau_destroy(rbx_handle_t handle);

/*
 * Executes a UTF-8 Luau chunk inside the sandbox (no os/io/debug/package/require,
 * readonly globals, memory + per-resume instruction ceilings, bounded logs).
 * Script errors are returned in `ChunkOutcome.ok == false` with RBX_OK transport;
 * transport/limit errors set `rbx_last_error`.
 */
rbx_status_t rbx_luau_run_chunk(rbx_handle_t handle,
                                const uint8_t *chunk_name_nul,
                                const uint8_t *source,
                                size_t source_len,
                                uint8_t *out,
                                size_t cap,
                                size_t *out_required);

/* Advances cooperative `task.spawn/defer/delay/wait` coroutines by dt_seconds. */
rbx_status_t rbx_luau_step(rbx_handle_t handle,
                           double dt_seconds,
                           uint8_t *out,
                           size_t cap,
                           size_t *out_required);
rbx_status_t rbx_luau_reset(rbx_handle_t handle);

#ifdef __cplusplus
} /* extern "C" */
#endif

#endif /* RBX_LOWSPEC_CORE_H */
