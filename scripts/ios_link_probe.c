/*
 * ios_link_probe.c — forces Apple's linker (`ld`) to resolve every public C ABI v1
 * symbol from `librbx_tool.a` (and transitively Luau C++17 + Rust std) for arm64 iOS.
 *
 * The exported table is retained under `-dead_strip`, so linking a probe dylib proves
 * an Xcode app target with `Enable Bitcode = NO` + `-lc++` can consume the staticlib.
 * Used by `.github/workflows/ci.yml` (`ios-macos`); not part of the shipped library.
 */
#include "rbx_lowspec_core.h"

typedef void rbx_probe_fn_t(void);

__attribute__((visibility("default")))
rbx_probe_fn_t *const rbx_ios_link_probe_table[] = {
    (rbx_probe_fn_t *)rbx_abi_version,
    (rbx_probe_fn_t *)rbx_max_handle_count,
    (rbx_probe_fn_t *)rbx_live_handle_count,
    (rbx_probe_fn_t *)rbx_global_last_error,
    (rbx_probe_fn_t *)rbx_last_error,
    (rbx_probe_fn_t *)rbx_handle_last_json,
    (rbx_probe_fn_t *)rbx_describe_device,
    (rbx_probe_fn_t *)rbx_engine_create,
    (rbx_probe_fn_t *)rbx_engine_destroy,
    (rbx_probe_fn_t *)rbx_engine_set_quality,
    (rbx_probe_fn_t *)rbx_engine_tick,
    (rbx_probe_fn_t *)rbx_texture_plan,
    (rbx_probe_fn_t *)rbx_luau_create,
    (rbx_probe_fn_t *)rbx_luau_destroy,
    (rbx_probe_fn_t *)rbx_luau_run_chunk,
    (rbx_probe_fn_t *)rbx_luau_step,
    (rbx_probe_fn_t *)rbx_luau_reset,
};

__attribute__((visibility("default")))
size_t rbx_ios_link_probe_count(void) {
    return sizeof(rbx_ios_link_probe_table) / sizeof(rbx_ios_link_probe_table[0]);
}
