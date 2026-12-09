#import "RbxMetalFormats.h"

#import <string.h>

typedef struct {
    const char *name;
    MTLPixelFormat format;
    RbxMetalFormatFamily family;
    uint8_t bytes_per_block;
    uint8_t block_w;
    uint8_t block_h;
    bool srgb;
} FormatEntry;

#define ASTC_PAIR(W, H)                                                                       \
    {"astc_" #W "x" #H "_ldr", MTLPixelFormatASTC_##W##x##H##_LDR,                            \
     RbxMetalFormatFamilyAstc, 16, W, H, false},                                              \
    {"astc_" #W "x" #H "_srgb", MTLPixelFormatASTC_##W##x##H##_sRGB,                          \
     RbxMetalFormatFamilyAstc, 16, W, H, true}

// Keep in lockstep with `crates/rbx-place/src/texture_plan.rs`
// (`emitted_metal_format_names_match_objc_bridge_contract`) and `scripts/test_metal_formats.m`.
//
// PVRTC is soft-deprecated starting with the iOS 18 / macOS 15 SDKs in favor of ASTC/ETC2/BC,
// but A8/A8X/A9 2 GB targets still consume native PVRTC KTX1 blocks directly (4x–8x smaller
// than RGBA8). Silence only these four intentional legacy constants; keep deprecation
// warnings as errors everywhere else.
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
static const FormatEntry kPvrtcEntries[] = {
    {"pvrtcRGBA_2BPP", MTLPixelFormatPVRTC_RGBA_2BPP, RbxMetalFormatFamilyPvrtc2, 8, 8, 4, false},
    {"pvrtcRGBA_2BPP_srgb", MTLPixelFormatPVRTC_RGBA_2BPP_sRGB, RbxMetalFormatFamilyPvrtc2, 8, 8, 4, true},
    {"pvrtcRGBA_4BPP", MTLPixelFormatPVRTC_RGBA_4BPP, RbxMetalFormatFamilyPvrtc4, 8, 4, 4, false},
    {"pvrtcRGBA_4BPP_srgb", MTLPixelFormatPVRTC_RGBA_4BPP_sRGB, RbxMetalFormatFamilyPvrtc4, 8, 4, 4, true},
};
#pragma clang diagnostic pop

static const FormatEntry kEntries[] = {
    // ETC1 -> ETC2 bit-compatible blocks & native ETC2 / EAC.
    {"etc2_rgb8", MTLPixelFormatETC2_RGB8, RbxMetalFormatFamilyEtc2, 8, 4, 4, false},
    {"etc2_rgb8_srgb", MTLPixelFormatETC2_RGB8_sRGB, RbxMetalFormatFamilyEtc2, 8, 4, 4, true},
    {"etc2_rgb8a1", MTLPixelFormatETC2_RGB8A1, RbxMetalFormatFamilyEtc2, 8, 4, 4, false},
    {"etc2_rgb8a1_srgb", MTLPixelFormatETC2_RGB8A1_sRGB, RbxMetalFormatFamilyEtc2, 8, 4, 4, true},
    {"etc2_eac_rgba8", MTLPixelFormatEAC_RGBA8, RbxMetalFormatFamilyEacRgba8, 16, 4, 4, false},
    {"etc2_eac_rgba8_srgb", MTLPixelFormatEAC_RGBA8_sRGB, RbxMetalFormatFamilyEacRgba8, 16, 4, 4, true},
    // Alias accepted for host-authored plans; Rust emits `etc2_eac_rgba8[_srgb]`.
    {"eac_rgba8", MTLPixelFormatEAC_RGBA8, RbxMetalFormatFamilyEacRgba8, 16, 4, 4, false},
    {"eac_rgba8_srgb", MTLPixelFormatEAC_RGBA8_sRGB, RbxMetalFormatFamilyEacRgba8, 16, 4, 4, true},

    // ASTC LDR: all 12 standard 2D footprints, linear and sRGB.
    ASTC_PAIR(4, 4),
    ASTC_PAIR(5, 4),
    ASTC_PAIR(5, 5),
    ASTC_PAIR(6, 5),
    ASTC_PAIR(6, 6),
    ASTC_PAIR(8, 5),
    ASTC_PAIR(8, 6),
    ASTC_PAIR(8, 8),
    ASTC_PAIR(10, 5),
    ASTC_PAIR(10, 6),
    ASTC_PAIR(10, 8),
    ASTC_PAIR(10, 10),

    // Uncompressed / host-expanded formats.
    {"r8Unorm", MTLPixelFormatR8Unorm, RbxMetalFormatFamilyUncompressed, 1, 1, 1, false},
    {"rg8Unorm", MTLPixelFormatRG8Unorm, RbxMetalFormatFamilyUncompressed, 2, 1, 1, false},
    {"r16Unorm", MTLPixelFormatR16Unorm, RbxMetalFormatFamilyUncompressed, 2, 1, 1, false},
    {"rgba8Unorm", MTLPixelFormatRGBA8Unorm, RbxMetalFormatFamilyUncompressed, 4, 1, 1, false},
    {"rgba8Unorm_srgb", MTLPixelFormatRGBA8Unorm_sRGB, RbxMetalFormatFamilyUncompressed, 4, 1, 1, true},
    {"bgra8Unorm", MTLPixelFormatBGRA8Unorm, RbxMetalFormatFamilyUncompressed, 4, 1, 1, false},
    {"bgra8Unorm_srgb", MTLPixelFormatBGRA8Unorm_sRGB, RbxMetalFormatFamilyUncompressed, 4, 1, 1, true},
};

bool RbxResolveMetalFormatInfo(NSString *name, RbxMetalFormatInfo *out_info) {
    if (out_info == NULL) {
        return false;
    }
    memset(out_info, 0, sizeof(*out_info));
    out_info->pixel_format = MTLPixelFormatInvalid;
    if (name == nil) {
        return false;
    }
    const char *utf8 = [name UTF8String];
    if (utf8 == NULL) {
        return false;
    }
    static const struct {
        const FormatEntry *entries;
        size_t count;
    } kTables[] = {
        {kPvrtcEntries, sizeof(kPvrtcEntries) / sizeof(kPvrtcEntries[0])},
        {kEntries, sizeof(kEntries) / sizeof(kEntries[0])},
    };
    for (size_t t = 0; t < sizeof(kTables) / sizeof(kTables[0]); t++) {
        for (size_t i = 0; i < kTables[t].count; i++) {
            const FormatEntry *e = &kTables[t].entries[i];
            if (strcmp(utf8, e->name) == 0) {
                out_info->pixel_format = e->format;
                out_info->family = e->family;
                out_info->bytes_per_block = e->bytes_per_block;
                out_info->block_width = e->block_w;
                out_info->block_height = e->block_h;
                out_info->is_srgb = e->srgb ? 1 : 0;
                return true;
            }
        }
    }
    return false;
}

bool RbxDeviceSupportsMetalFormat(id<MTLDevice> device, const RbxMetalFormatInfo *info) {
    if (device == nil || info == NULL) {
        return false;
    }
    // MTLGPUFamily is cumulative within the Apple series (AppleN supports Apple1..N).
    // Deployment floor is iOS 14.0, so MTLGPUFamilyApple1/Apple2 (iOS 13.0+) are always
    // callable without availability branching.
    switch (info->family) {
        case RbxMetalFormatFamilyUncompressed:
            return info->pixel_format != MTLPixelFormatInvalid;
        case RbxMetalFormatFamilyPvrtc2:
        case RbxMetalFormatFamilyPvrtc4:
            return [device supportsFamily:MTLGPUFamilyApple1];
        case RbxMetalFormatFamilyEtc2:
        case RbxMetalFormatFamilyEacRgba8:
        case RbxMetalFormatFamilyAstc:
            return [device supportsFamily:MTLGPUFamilyApple2];
    }
    return false;
}
