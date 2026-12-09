//
// RbxMetalFormats.h — Objective-C bridge between `rbx-place` `metal_pixel_format`
// plan names and Apple's `<Metal/MTLPixelFormat.h>` constants.
//
// Why Objective-C instead of Swift enum-case spelling:
//   Clang's Swift importer renames leading acronym/underscored MTLPixelFormat cases
//   differently from their C identifiers (e.g. MTLPixelFormatASTC_4x4_LDR), and the
//   exact Swift case spelling has changed across Swift/Xcode importer revisions.
//   Referencing `MTLPixelFormat*` directly in .m keeps every constant compile-checked
//   against the active iphoneos SDK without magic raw values or guessed Swift names.
//

#import <Foundation/Foundation.h>
#import <Metal/Metal.h>

NS_ASSUME_NONNULL_BEGIN

typedef NS_ENUM(uint8_t, RbxMetalFormatFamily) {
    RbxMetalFormatFamilyUncompressed = 0,
    /// PVRTC 2 bpp: 8x4 logical block, 8 B/block, minimum 2x2 blocks (16x8 texels).
    RbxMetalFormatFamilyPvrtc2 = 1,
    /// PVRTC 4 bpp: 4x4 logical block, 8 B/block, minimum 2x2 blocks (8x8 texels).
    RbxMetalFormatFamilyPvrtc4 = 2,
    /// ETC2 RGB8 / RGB8A1: 4x4 block, 8 B/block.
    RbxMetalFormatFamilyEtc2 = 3,
    /// EAC/ETC2 RGBA8: 4x4 block, 16 B/block.
    RbxMetalFormatFamilyEacRgba8 = 4,
    /// ASTC LDR: `block_width` x `block_height` footprint, 16 B/block.
    RbxMetalFormatFamilyAstc = 5,
};

typedef struct {
    MTLPixelFormat pixel_format;
    RbxMetalFormatFamily family;
    /// Uncompressed: bytes per texel (1/2/4). Compressed: bytes per block (8/16).
    uint8_t bytes_per_block;
    /// Uncompressed: 1. Compressed: block width in texels (ASTC uses its own footprint).
    uint8_t block_width;
    /// Uncompressed: 1. Compressed: block height in texels (ASTC uses its own footprint).
    uint8_t block_height;
    uint8_t is_srgb;
} RbxMetalFormatInfo;

/// Resolves a `TextureUploadPlan.metal_pixel_format` string emitted by `rbx-place`.
/// Returns `false` (leaving `*out_info` zeroed) for unknown names — callers must fail
/// closed rather than falling back to full-size RGBA8 on 2 GB devices.
FOUNDATION_EXPORT bool RbxResolveMetalFormatInfo(NSString *name,
                                                 RbxMetalFormatInfo *_Nullable out_info);

/// Hardware capability gate:
///   - uncompressed: any MTLDevice;
///   - PVRTC: cumulative Apple GPU family 1+ (A7+ / Apple silicon);
///   - ETC2 / EAC / ASTC LDR: cumulative Apple GPU family 2+ (A8 / A8X / A9 and newer).
FOUNDATION_EXPORT bool RbxDeviceSupportsMetalFormat(id<MTLDevice> _Nullable device,
                                                    const RbxMetalFormatInfo *_Nullable info);

NS_ASSUME_NONNULL_END
