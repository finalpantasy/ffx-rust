// ffx-host's world/UI split (crates/ffx-host/src/gfx/split.rs): the world's
// copy drawn under the UI, over the whole target (a quad strip, no
// vertices). `crop` is the part of the world texture that covers the
// target (u, v, width, height); `mode.x` 1 reads one texel per pixel
// (the target and the texture the same size, no crop), else the crop is
// sampled with filtering.
struct V {
    float4 pos : SV_Position;
    float2 uv : TEXCOORD0;
};

V vs_main(uint id : SV_VertexID) {
    V o;
    float2 t = float2(id & 1, id >> 1);
    o.uv = t;
    o.pos = float4(t.x * 2.0 - 1.0, 1.0 - t.y * 2.0, 0.0, 1.0);
    return o;
}

cbuffer Crop : register(b0) {
    float4 crop;
    float4 mode;
};

Texture2D<float4> world : register(t0);
SamplerState linear_clamp : register(s0);

float4 ps_main(V i) : SV_Target {
    if (mode.x > 0.5) {
        return world.Load(int3(int2(i.pos.xy), 0));
    }
    return world.Sample(linear_clamp, crop.xy + i.uv * crop.zw);
}
