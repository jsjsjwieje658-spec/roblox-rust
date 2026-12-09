//
// test_metal_formats.m — host-runnable check of RbxMetalFormats.{h,m} on macOS CI.
// Verifies every name `rbx-place` can emit resolves to a real SDK MTLPixelFormat with
// the exact block geometry Swift uses for buffer->texture blits, and unknown names fail closed.
//
// Run on macOS:
//   xcrun clang -fobjc-arc -Wall -Wextra -Werror -I ios/LowSpecCore \
//     ios/LowSpecCore/RbxMetalFormats.m scripts/test_metal_formats.m \
//     -framework Foundation -framework Metal -o /tmp/test_metal_formats && /tmp/test_metal_formats
//

#import "RbxMetalFormats.h"

#include <assert.h>
#include <stdio.h>
#include <string.h>

static void expect_ok(NSString *name, RbxMetalFormatFamily fam, uint8_t bpp,
                      uint8_t bw, uint8_t bh, uint8_t srgb) {
    RbxMetalFormatInfo info;
    bool ok = RbxResolveMetalFormatInfo(name, &info);
    if (!ok || info.pixel_format == MTLPixelFormatInvalid || info.family != fam ||
        info.bytes_per_block != bpp || info.block_width != bw || info.block_height != bh ||
        info.is_srgb != srgb) {
        fprintf(stderr, "mismatch for %s: ok=%d fmt=%lu fam=%u bpp=%u bw=%u bh=%u srgb=%u\n",
                name.UTF8String, ok, (unsigned long)info.pixel_format, info.family,
                info.bytes_per_block, info.block_width, info.block_height, info.is_srgb);
        assert(false);
    }
}

static void expect_astc(unsigned w, unsigned h) {
    NSString *ldr = [NSString stringWithFormat:@"astc_%ux%u_ldr", w, h];
    NSString *srgb = [NSString stringWithFormat:@"astc_%ux%u_srgb", w, h];
    expect_ok(ldr, RbxMetalFormatFamilyAstc, 16, (uint8_t)w, (uint8_t)h, 0);
    expect_ok(srgb, RbxMetalFormatFamilyAstc, 16, (uint8_t)w, (uint8_t)h, 1);
}

static void expect_rejected(NSString *name) {
    RbxMetalFormatInfo info;
    memset(&info, 0xFF, sizeof(info));
    assert(!RbxResolveMetalFormatInfo(name, &info));
    assert(info.pixel_format == MTLPixelFormatInvalid);
    assert(info.bytes_per_block == 0 && info.block_width == 0 && info.block_height == 0);
}

int main(void) {
    @autoreleasepool {
        // Exact names emitted by `crates/rbx-place/src/texture_plan.rs`.
        expect_ok(@"pvrtcRGBA_2BPP", RbxMetalFormatFamilyPvrtc2, 8, 8, 4, 0);
        expect_ok(@"pvrtcRGBA_4BPP", RbxMetalFormatFamilyPvrtc4, 8, 4, 4, 0);
        expect_ok(@"etc2_rgb8", RbxMetalFormatFamilyEtc2, 8, 4, 4, 0);
        expect_ok(@"etc2_rgb8_srgb", RbxMetalFormatFamilyEtc2, 8, 4, 4, 1);
        expect_ok(@"etc2_rgb8a1", RbxMetalFormatFamilyEtc2, 8, 4, 4, 0);
        expect_ok(@"etc2_rgb8a1_srgb", RbxMetalFormatFamilyEtc2, 8, 4, 4, 1);
        expect_ok(@"etc2_eac_rgba8", RbxMetalFormatFamilyEacRgba8, 16, 4, 4, 0);
        expect_ok(@"etc2_eac_rgba8_srgb", RbxMetalFormatFamilyEacRgba8, 16, 4, 4, 1);

        const unsigned footprints[][2] = {
            {4, 4}, {5, 4}, {5, 5}, {6, 5}, {6, 6}, {8, 5},
            {8, 6}, {8, 8}, {10, 5}, {10, 6}, {10, 8}, {10, 10},
        };
        for (size_t i = 0; i < sizeof(footprints) / sizeof(footprints[0]); i++) {
            expect_astc(footprints[i][0], footprints[i][1]);
        }

        expect_ok(@"r8Unorm", RbxMetalFormatFamilyUncompressed, 1, 1, 1, 0);
        expect_ok(@"rg8Unorm", RbxMetalFormatFamilyUncompressed, 2, 1, 1, 0);
        expect_ok(@"r16Unorm", RbxMetalFormatFamilyUncompressed, 2, 1, 1, 0);
        expect_ok(@"rgba8Unorm", RbxMetalFormatFamilyUncompressed, 4, 1, 1, 0);
        expect_ok(@"rgba8Unorm_srgb", RbxMetalFormatFamilyUncompressed, 4, 1, 1, 1);

        // Fail closed on Swift-importer spellings, desktop BCn, HDR, and non-standard blocks.
        expect_rejected(@"etc2RGB8");
        expect_rejected(@"astc4x4LDR");
        expect_rejected(@"rgba8Unorm_sRGB");
        expect_rejected(@"pvrtcRGBA_2bpp");
        expect_rejected(@"astc_7x7_ldr");
        expect_rejected(@"astc_4x4_hdr");
        expect_rejected(@"bc7Unorm");
        expect_rejected(@"");
        assert(!RbxResolveMetalFormatInfo(@"r8Unorm", NULL));

        RbxMetalFormatInfo r8;
        assert(RbxResolveMetalFormatInfo(@"r8Unorm", &r8));
        assert(!RbxDeviceSupportsMetalFormat(nil, &r8));
        assert(!RbxDeviceSupportsMetalFormat(nil, NULL));

        puts("test_metal_formats: all Rust->Metal format mappings verified");
    }
    return 0;
}
