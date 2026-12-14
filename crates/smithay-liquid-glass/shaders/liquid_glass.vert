#version 450

// 严格对应 src/types.rs 中的 GlassInstance (256 bytes = 16 x vec4, std430)
struct GlassInstance {
    vec4 rect;         // [0] xy = 左上角(px), zw = 宽高(px)
    vec4 radii;        // [1] r_tl, r_tr, r_br, r_bl
    vec4 params;       // [2] blur_center, blur_edge, refraction_px, magnification
    vec4 tint;         // [3] rgba
    vec4 extra;        // [4] saturation, luminance_roll_off, shadow_bleed_px, shadow_alpha
    vec4 optics;       // [5] material(0=clear,1=tinted), dispersion, bevel_ratio, press
    vec4 surface_fx;   // [6] frost_amount, inner_shading, rim_intensity, caustic_strength
    vec4 light;        // [7] press_light_local_x, press_light_local_y, radius_px, strength
    vec4 blob_rect;    // [8] dx, dy, half_w, half_h
    vec4 blob_params;  // [9] blob_radius, blob_melt_k, neck_x, neck_width
    vec4 drops[4];     // [10..13] dx, dy, radius, melt_k
    vec4 outline_rgba; // [14] r, g, b, a
    vec4 misc;         // [15] outline_width_px, stretch_x, stretch_y, glow_amount
};

layout(std430, set = 0, binding = 1) readonly buffer GlassBuffer {
    GlassInstance instances[];
};

layout(push_constant) uniform PushConstants {
    vec2 uScreenSize;
    vec2 uPointerPos;
    uint uInstanceOffset;
    float uLightMix;
    float uMipLodBias;
    float uSharpBicubic;
    vec2 uInnerUvScale;
    float uHasInner;
    float uPad0;
} pc;

layout(location = 0) out vec2 vLocalPos;
layout(location = 1) flat out uint vInstIdx;

const vec2 QUAD_CORNERS[4] = vec2[4](
    vec2(0.0, 0.0),
    vec2(1.0, 0.0),
    vec2(0.0, 1.0),
    vec2(1.0, 1.0)
);

void main() {
    uint idx = pc.uInstanceOffset + uint(gl_InstanceIndex);
    GlassInstance inst = instances[idx];
    vec2 corner = QUAD_CORNERS[gl_VertexIndex];

    vec2 halfSize = inst.rect.zw * 0.5;
    vec2 centerPx = inst.rect.xy + halfSize;

    // 动态联合包围盒：自动囊括主形状 + 第二融合体（Select/Menu/Cohesion）+ 最多 4 枚液滴 + 双层偏移阴影
    vec2 minLocal = -halfSize;
    vec2 maxLocal =  halfSize;

    if (inst.blob_params.y > 0.0 && inst.blob_rect.z > 0.0 && inst.blob_rect.w > 0.0) {
        float pad = inst.blob_params.y * 0.5;
        minLocal = min(minLocal, inst.blob_rect.xy - inst.blob_rect.zw - vec2(pad));
        maxLocal = max(maxLocal, inst.blob_rect.xy + inst.blob_rect.zw + vec2(pad));
    }

    for (int i = 0; i < 4; i++) {
        vec4 d = inst.drops[i];
        if (d.z > 0.0) {
            float r = d.z + d.w * 0.5;
            minLocal = min(minLocal, d.xy - vec2(r));
            maxLocal = max(maxLocal, d.xy + vec2(r));
        }
    }

    vec2 stretchBound = max(inst.misc.yz, vec2(1.0));
    minLocal *= stretchBound;
    maxLocal *= stretchBound;

    float bleed = max(inst.extra.z, 0.0) + 4.0;
    float bottomExtra = max(inst.extra.z * 0.65, 8.0);
    vec2 localMin = minLocal - vec2(bleed, bleed);
    vec2 localMax = maxLocal + vec2(bleed, bleed + bottomExtra);

    vec2 localPos = mix(localMin, localMax, corner);
    vec2 posPx = centerPx + localPos;

    vec2 ndc = (posPx / pc.uScreenSize) * 2.0 - 1.0;
    gl_Position = vec4(ndc, 0.0, 1.0);

    vLocalPos = localPos;
    vInstIdx = idx;
}
