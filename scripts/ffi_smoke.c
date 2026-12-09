/*
 * End-to-end C consumer smoke test for `ios/include/rbx_lowspec_core.h`.
 * Compiled by a real C compiler and linked against `librbx_tool.a` on the host
 * (see `scripts/test_c_abi_host.sh`). Uses only C11 + libc — no Rust test harness.
 */
#include "rbx_lowspec_core.h"

#include <assert.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

_Static_assert(sizeof(rbx_pool_sample_t) == 48, "rbx_pool_sample_t must be 48 bytes");
_Static_assert(offsetof(rbx_pool_sample_t, instance_bytes) == 24, "instance_bytes offset");
_Static_assert(offsetof(rbx_pool_sample_t, instances) == 32, "instances offset");
_Static_assert(offsetof(rbx_pool_sample_t, external_bytes) == 40, "external_bytes offset");
_Static_assert((int)RBX_PANIC_CONTAINED == 7, "status enum discriminants");

static char *read_cached_json(rbx_handle_t h) {
    size_t need = 0;
    unsigned char tiny[3] = {0xAA, 0xAA, 0xAA};
    size_t tiny_need = 0;
    rbx_status_t st = rbx_handle_last_json(h, tiny, sizeof(tiny), &tiny_need);
    assert(st == RBX_BUFFER_TOO_SMALL);
    assert(tiny[0] == '\0');
    assert(tiny_need > 0);

    char *buf = (char *)malloc(tiny_need + 1);
    assert(buf != NULL);
    st = rbx_handle_last_json(h, (uint8_t *)buf, tiny_need + 1, &need);
    assert(st == RBX_OK);
    assert(need == tiny_need);
    assert(buf[need] == '\0');
    return buf;
}

static unsigned long long extract_u64(const char *json, const char *key) {
    const char *p = strstr(json, key);
    assert(p != NULL);
    p = strchr(p, ':');
    assert(p != NULL);
    return strtoull(p + 1, NULL, 10);
}

int main(void) {
    assert(rbx_abi_version() == 1u);
    assert(rbx_max_handle_count() == 4096u);
    size_t live0 = rbx_live_handle_count();

    /* Pure query: standard two-call protocol. */
    size_t need = 0;
    assert(rbx_describe_device((const uint8_t *)"iPhone8,4", NULL, 0, &need) == RBX_OK);
    assert(need > 32);
    char *dev = (char *)malloc(need + 1);
    assert(dev != NULL);
    size_t got = 0;
    assert(rbx_describe_device((const uint8_t *)"iPhone8,4", (uint8_t *)dev, need + 1, &got) == RBX_OK);
    assert(got == need && dev[need] == '\0');
    assert(strstr(dev, "iphone_6s") != NULL);
    assert(strstr(dev, "A9") != NULL);
    free(dev);

    /* Unknown / zero handles are rejected without UB. */
    assert(rbx_engine_destroy(0) == RBX_INVALID_HANDLE);
    assert(rbx_engine_destroy(999999999ULL) == RBX_INVALID_HANDLE);

    /* Engine lifecycle + stateful tick executes ONCE even with NULL/tiny buffer. */
    const char *cfg = "{\"machine\":\"iPhone8,4\"}";
    rbx_handle_t eng = 0;
    assert(rbx_engine_create((const uint8_t *)cfg, strlen(cfg), &eng) == RBX_OK);
    assert(eng != 0 && (eng & 1u) == 1u);
    assert(rbx_live_handle_count() == live0 + 1u);

    rbx_pool_sample_t sample = {0};
    sample.texture_bytes = 16u * 1024u * 1024u;
    sample.mesh_bytes = 8u * 1024u * 1024u;
    sample.script_bytes = 2u * 1024u * 1024u;
    sample.instance_bytes = 4u * 1024u * 1024u;
    sample.instances = 1500;

    need = 0;
    assert(rbx_engine_tick(eng, 1.0 / 30.0, sample, NULL, 0, &need) == RBX_OK);
    char *t1 = read_cached_json(eng);
    unsigned long long sim1 = extract_u64(t1, "\"sim_time_ns\"");

    /* Re-reading cache must not advance simulation time. */
    char *t1_again = read_cached_json(eng);
    assert(strcmp(t1, t1_again) == 0);
    free(t1_again);

    assert(rbx_engine_tick(eng, 1.0 / 30.0, sample, NULL, 0, &need) == RBX_OK);
    char *t2 = read_cached_json(eng);
    unsigned long long sim2 = extract_u64(t2, "\"sim_time_ns\"");
    assert(sim2 > sim1);
    free(t1);
    free(t2);

    assert(rbx_engine_tick(eng, -1.0, sample, NULL, 0, &need) == RBX_INVALID_ARGUMENT);
    assert(rbx_engine_set_quality(eng, 0) == RBX_OK);
    char *qjson = read_cached_json(eng);
    assert(strstr(qjson, "\"level\":\"ultra_low\"") != NULL);
    assert(strstr(qjson, "\"render_scale_permille\":550") != NULL);
    free(qjson);
    assert(rbx_engine_set_quality(eng, 9) == RBX_INVALID_ARGUMENT);
    qjson = read_cached_json(eng);
    assert(strstr(qjson, "\"level\":\"ultra_low\"") != NULL);
    free(qjson);

    /* Wrong-kind handle is InvalidHandle, never a type-confused deref. */
    rbx_handle_t vm = 0;
    assert(rbx_luau_create(NULL, 0, &vm) == RBX_OK);
    assert(vm != 0 && vm != eng);
    assert(rbx_luau_step(eng, 0.01, NULL, 0, &need) == RBX_INVALID_HANDLE);
    assert(rbx_engine_destroy(vm) == RBX_INVALID_HANDLE);

    /* Sandboxed Luau: allowed math succeeds; `os` is absent (script error, transport OK). */
    const char *ok_src = "local v = Vector3.new(1,2,3)\nreturn v:Dot(Vector3.one)\n";
    assert(rbx_luau_run_chunk(vm, (const uint8_t *)"dot", (const uint8_t *)ok_src, strlen(ok_src), NULL, 0, &need) == RBX_OK);
    char *chunk = read_cached_json(vm);
    assert(strstr(chunk, "\"ok\":true") != NULL);
    assert(strstr(chunk, "\"returned\":\"6\"") != NULL);
    free(chunk);

    const char *bad_src = "return os.time()\n";
    assert(rbx_luau_run_chunk(vm, (const uint8_t *)"sandbox", (const uint8_t *)bad_src, strlen(bad_src), NULL, 0, &need) == RBX_OK);
    chunk = read_cached_json(vm);
    assert(strstr(chunk, "\"ok\":false") != NULL);
    free(chunk);

    assert(rbx_luau_reset(vm) == RBX_OK);
    need = 123;
    assert(rbx_handle_last_json(vm, NULL, 0, &need) == RBX_OK);
    assert(need == 0);

    assert(rbx_luau_destroy(vm) == RBX_OK);
    assert(rbx_luau_destroy(vm) == RBX_INVALID_HANDLE);
    assert(rbx_engine_destroy(eng) == RBX_OK);
    assert(rbx_engine_destroy(eng) == RBX_INVALID_HANDLE);
    assert(rbx_live_handle_count() == live0);

    puts("ffi_smoke: ALL C ABI v1 checks passed");
    return 0;
}
