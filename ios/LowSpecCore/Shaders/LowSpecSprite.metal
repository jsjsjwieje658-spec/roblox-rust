// LowSpecSprite.metal — clean-room minimal textured-unlit shader for the host shell.
// Deliberately independent of Roblox's `shaders_metal_ios.pack` (RBXS proprietary ABI).
// One texture fetch, no shadows/post-FX; suitable as a starting point on A8X/A9.

#include <metal_stdlib>
using namespace metal;

struct SpriteVertex {
    float2 position [[attribute(0)]];
    float2 uv       [[attribute(1)]];
    float4 color    [[attribute(2)]];
};

struct SpriteUniforms {
    float4x4 viewProj;
};

struct SpriteOut {
    float4 position [[position]];
    float2 uv;
    float4 color;
};

vertex SpriteOut lowspec_sprite_vertex(
    SpriteVertex in [[stage_in]],
    constant SpriteUniforms &u [[buffer(1)]]
) {
    SpriteOut out;
    out.position = u.viewProj * float4(in.position, 0.0, 1.0);
    out.uv = in.uv;
    out.color = in.color;
    return out;
}

fragment half4 lowspec_sprite_fragment(
    SpriteOut in [[stage_in]],
    texture2d<half, access::sample> tex [[texture(0)]],
    sampler linearClamp [[sampler(0)]]
) {
    half4 c = tex.sample(linearClamp, in.uv) * half4(in.color);
    return c;
}
