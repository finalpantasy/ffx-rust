// ffx-host's painter for the mods' overlay (crates/ffx-host/src/gfx/overlay.rs):
// egui's triangles, premultiplied colours times the texture, positions in
// the back buffer's pixels.
cbuffer Screen : register(b0) {
    float4 size; // the back buffer's width and height in pixels
};

struct VIn {
    float2 pos : POSITION;
    float2 uv : TEXCOORD0;
    float4 color : COLOR0;
};

struct V {
    float4 pos : SV_Position;
    float2 uv : TEXCOORD0;
    float4 color : COLOR0;
};

V vs_main(VIn i) {
    V o;
    o.pos = float4(i.pos.x / size.x * 2.0 - 1.0, 1.0 - i.pos.y / size.y * 2.0, 0.0, 1.0);
    o.uv = i.uv;
    o.color = i.color;
    return o;
}

Texture2D<float4> image : register(t0);
SamplerState linear_clamp : register(s0);

float4 ps_main(V i) : SV_Target {
    return i.color * image.Sample(linear_clamp, i.uv);
}
