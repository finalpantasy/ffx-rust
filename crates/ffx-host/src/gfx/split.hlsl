// ffx-host's world/UI split (crates/ffx-host/src/gfx/split.rs): the world's
// copy drawn under the UI, over the whole target (a quad strip, no
// vertices), as the game's own camera would see it. The world was drawn
// with the camera turned by `head` (a quaternion, OpenXR's axes) and the
// extent `render`; the target shows the extent `game` (tangents left,
// right, up, down) straight ahead: each pixel's ray is turned into the
// drawn camera's and looked up there (`world_uv` in split.rs does the
// same on the CPU). `mode.x` 1 reads one texel per pixel instead (the
// views the same, the target and the texture the same size).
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

cbuffer Views : register(b0) {
    float4 game;   // left, right, up, down
    float4 render; // left, right, up, down
    float4 head;   // x, y, z, w
    float4 mode;
};

// `v` turned by the inverse of the unit quaternion `q`
float3 unturn(float4 q, float3 v) {
    float3 u = -q.xyz;
    return v + 2.0 * cross(u, cross(u, v) + q.w * v);
}

Texture2D<float4> world : register(t0);
SamplerState linear_clamp : register(s0);

float4 ps_main(V i) : SV_Target {
    if (mode.x > 0.5) {
        return world.Load(int3(int2(i.pos.xy), 0));
    }
    float3 ray = float3(lerp(game.x, game.y, i.uv.x), lerp(game.z, game.w, i.uv.y), -1.0);
    float3 r = unturn(head, ray);
    if (r.z > -1e-4) {
        return float4(0.0, 0.0, 0.0, 0.0);
    }
    float2 p = r.xy / -r.z;
    float2 uv = float2((p.x - render.x) / (render.y - render.x), (render.z - p.y) / (render.z - render.w));
    if (any(uv < 0.0) || any(uv > 1.0)) {
        return float4(0.0, 0.0, 0.0, 0.0);
    }
    return world.Sample(linear_clamp, uv);
}
