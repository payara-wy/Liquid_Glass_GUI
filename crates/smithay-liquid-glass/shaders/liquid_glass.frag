#version 450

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

layout(set = 0, binding = 0) uniform sampler2D uBackdropMip;
layout(std430, set = 0, binding = 1) readonly buffer GlassBuffer {
    GlassInstance instances[];
};
layout(set = 0, binding = 2) uniform sampler2D uBackdropSharp;
layout(set = 0, binding = 3) uniform sampler2D uInnerContent;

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

layout(location = 0) in vec2 vLocalPos;
layout(location = 1) flat in uint vInstIdx;

layout(location = 0) out vec4 fragColor;

float sdRoundedBox4(vec2 p, vec2 b, vec4 r) {
    // Vulkan Y 向下：p.y < 0 为上方
    float rad = (p.x < 0.0) ? ((p.y < 0.0) ? r.x : r.w) : ((p.y < 0.0) ? r.y : r.z);
    rad = min(rad, min(b.x, b.y));
    vec2 q = abs(p) - b + rad;
    return min(max(q.x, q.y), 0.0) + length(max(q, 0.0)) - rad;
}

float melt(float a, float b, float k) {
    if (k <= 0.001) {
        return min(a, b);
    }
    float h = clamp(0.5 + 0.5 * (a - b) / k, 0.0, 1.0);
    return mix(a, b, h) - k * h * (1.0 - h);
}

// 评估完整复合液态玻璃 SDF：支持实例级无发散早退（~85% 控件跳过水滴与形变体循环）
float evalShape(vec2 p, GlassInstance inst, vec2 halfSize, bool hasDrops, bool hasBlob) {
    float s = sdRoundedBox4(p, halfSize, inst.radii);

    if (hasDrops) {
        for (int i = 0; i < 4; i++) {
            vec4 dr = inst.drops[i];
            if (dr.z > 0.0) {
                float d = length(p - dr.xy) - dr.z;
                s = melt(d, s, dr.w);
            }
        }
    }

    if (hasBlob) {
        float bd = sdRoundedBox4(p - inst.blob_rect.xy, inst.blob_rect.zw, vec4(inst.blob_params.x));
        float k = inst.blob_params.y;
        if (inst.blob_params.w > 0.0) {
            // 对齐 bilalgursen/liquid-glass blobSoft: 细颈随张开距离指数收窄直至拉断
            float n = (p.x - inst.blob_params.z) / inst.blob_params.w;
            k *= exp(0.2 - sqrt(n * n + 0.04));
        }
        s = melt(bd, s, k);
    }

    return s;
}

float dim1(float k) {
    return pow(clamp(k, 0.0, 1.0), 1.0 / 2.2);
}

vec3 dim3(vec3 k) {
    return pow(clamp(k, 0.0, 1.0), vec3(1.0 / 2.2));
}

float domeHeightFromDist(float d, float bevel) {
    float t = pow(clamp(-d / max(bevel, 1.0), 0.0, 1.0), 1.0 / 1.4);
    return sqrt(max(0.0, 1.0 - (1.0 - t) * (1.0 - t)));
}

vec3 adjustSaturationAndRollOff(vec3 rgb, float saturation, float rollOff) {
    float luma = dot(rgb, vec3(0.2126, 0.7152, 0.0722));
    vec3 satColor = max(mix(vec3(luma), rgb, saturation), 0.0);
    if (rollOff > 0.0) {
        satColor = satColor / (1.0 + satColor * rollOff);
    }
    return satColor;
}

vec2 pxToUv(vec2 px) {
    return clamp(px / pc.uScreenSize, 0.0005, 0.9995);
}

// 玻璃夹层独立清晰图标纹理采样（支持子区复用 uv_scale 严格边界裁剪，永不渗入无效后备像素）
vec4 sampleInnerContentPx(vec2 px) {
    vec2 uv = px / pc.uScreenSize;
    if (uv.x <= 0.0 || uv.y <= 0.0 || uv.x >= 1.0 || uv.y >= 1.0) {
        return vec4(0.0);
    }
    vec2 texSize = max(vec2(textureSize(uInnerContent, 0)), vec2(1.0));
    vec2 halfTexel = 0.5 / texSize;
    vec2 maxUv = max(pc.uInnerUvScale - halfTexel, halfTexel);
    vec2 scaled = clamp(uv * pc.uInnerUvScale, halfTexel, maxUv);
    return texture(uInnerContent, scaled);
}

// 5-tap 优化 Catmull-Rom 双三次锐利采样（全分辨率 uBackdropSharp）：
// - 像素中心对齐时（f=0）100% 位等价直采；
// - 凸透镜放大（Tabs/Slider/Switch）与弧缘折射（Badge/DateReel/Checkbox）时通过负瓣抵消双线性糊化，保持清晰笔画！
vec3 sampleSharpBicubic(vec2 uv) {
    vec2 texSize = vec2(textureSize(uBackdropSharp, 0));
    vec2 invTexSize = 1.0 / texSize;
    vec2 pos = uv * texSize - 0.5;
    vec2 base = floor(pos);
    vec2 f = pos - base;

    // 稍强锐度张力 C = 0.65，消除 1x 分辨率透镜轻度放大时的软边
    const float C = 0.65;
    vec2 f2 = f * f;
    vec2 f3 = f2 * f;
    vec2 w0 = C * (-f + 2.0 * f2 - f3);
    vec2 w1 = 1.0 + (C - 3.0) * f2 + (2.0 - C) * f3;
    vec2 w2 = C * f + (3.0 - 2.0 * C) * f2 + (C - 2.0) * f3;
    vec2 w3 = C * (-f2 + f3);

    vec2 w12 = w1 + w2;
    vec2 o12 = w2 / max(w12, vec2(1e-5));

    vec2 minUv = invTexSize * 0.5;
    vec2 maxUv = 1.0 - minUv;
    vec2 tc0  = clamp((base - 0.5) * invTexSize, minUv, maxUv);
    vec2 tc12 = clamp((base + 0.5 + o12) * invTexSize, minUv, maxUv);
    vec2 tc3  = clamp((base + 2.5) * invTexSize, minUv, maxUv);

    vec3 c = vec3(0.0);
    c += texture(uBackdropSharp, vec2(tc12.x, tc0.y)).rgb  * (w12.x * w0.y);
    c += texture(uBackdropSharp, vec2(tc0.x,  tc12.y)).rgb * (w0.x  * w12.y);
    c += texture(uBackdropSharp, vec2(tc12.x, tc12.y)).rgb * (w12.x * w12.y);
    c += texture(uBackdropSharp, vec2(tc3.x,  tc12.y)).rgb * (w3.x  * w12.y);
    c += texture(uBackdropSharp, vec2(tc12.x, tc3.y)).rgb  * (w12.x * w3.y);
    float wSum = w12.x * w0.y + w0.x * w12.y + w12.x * w12.y + w3.x * w12.y + w12.x * w3.y;
    return clamp(c / max(wSum, 1e-5), 0.0, 1.0);
}

// 单次双线性快速采样（用于低功耗/ARM 核显档位 uSharpBicubic < 0.5，以及外缘 RGB 色散 3-tap 降带宽路径）
vec3 sampleBackdropFast(vec2 uv, float rawLod) {
    float clamped = max(rawLod, 0.0);
    if (clamped <= 0.02) {
        return texture(uBackdropSharp, uv).rgb;
    }
    if (pc.uMipLodBias < -0.5) {
        if (clamped < 1.0) {
            return mix(texture(uBackdropSharp, uv).rgb, textureLod(uBackdropMip, uv, 0.0).rgb, clamped);
        }
        return textureLod(uBackdropMip, uv, clamped - 1.0).rgb;
    }
    return textureLod(uBackdropMip, uv, clamped).rgb;
}

// 统一背景采样：由 PushConstant uSharpBicubic 动态控制 5-tap Catmull-Rom 锐化 vs 1-tap 硬件双线性；
// rawLod >= 1.0 沿用 13-Tap Mip 金字塔，兼顾极致清晰度与 ARM/低功耗带宽上限！
vec3 sampleBackdrop(vec2 uv, float rawLod) {
    if (pc.uSharpBicubic < 0.5) {
        return sampleBackdropFast(uv, rawLod);
    }
    float clamped = max(rawLod, 0.0);
    if (clamped <= 0.02) {
        return sampleSharpBicubic(uv);
    }
    if (pc.uMipLodBias < -0.5) {
        if (clamped < 1.0) {
            vec3 sharp = sampleSharpBicubic(uv);
            vec3 half0 = textureLod(uBackdropMip, uv, 0.0).rgb;
            return mix(sharp, half0, clamped);
        }
        return textureLod(uBackdropMip, uv, clamped - 1.0).rgb;
    }
    if (clamped < 1.0) {
        vec3 sharp = sampleSharpBicubic(uv);
        vec3 mip1 = textureLod(uBackdropMip, uv, 1.0).rgb;
        return mix(sharp, mip1, clamped);
    }
    return textureLod(uBackdropMip, uv, clamped).rgb;
}

// 7-Tap 连续光谱色散采样（对齐上游 Glisse / 3.4 光学模型）：
// 在边缘折射带用 7 个加权采样消除 3-tap 红绿蓝分离断层，能量守恒且低功耗档位自动回退至 3-tap。
vec3 sampleDispersed7(vec2 basePos, vec2 bend, float split, float rawLod) {
    vec2 spread = bend * split;
    float wide = max(rawLod, 0.0);
    vec3 a = sampleBackdropFast(pxToUv(basePos + bend + spread), wide);
    vec3 b = sampleBackdropFast(pxToUv(basePos + bend + spread * 0.6667), wide);
    vec3 c = sampleBackdropFast(pxToUv(basePos + bend + spread * 0.3333), wide);
    vec3 d = sampleBackdropFast(pxToUv(basePos + bend), wide);
    vec3 f = sampleBackdropFast(pxToUv(basePos + bend - spread * 0.3333), wide);
    vec3 g = sampleBackdropFast(pxToUv(basePos + bend - spread * 0.6667), wide);
    vec3 k = sampleBackdropFast(pxToUv(basePos + bend - spread), wide);
    return vec3(
        (a.r + b.r * 0.6667 + c.r * 0.3333) * 0.5,
        (b.g * 0.3333 + c.g * 0.6667 + d.g + f.g * 0.6667 + g.g * 0.3333) / 3.0,
        (f.b * 0.3333 + g.b * 0.6667 + k.b) * 0.5
    );
}

void main() {
    GlassInstance inst = instances[vInstIdx];
    if (inst.rect.z <= 0.0 || inst.rect.w <= 0.0) {
        discard;
    }
    vec2 halfSize = inst.rect.zw * 0.5;
    vec2 centerPx = inst.rect.xy + halfSize;

    // 实例级 Warp-Uniform 标志：同一面板所有像素走完全一致分支，零 SIMD 发散
    bool hasDrops = (inst.drops[0].z > 0.0) || (inst.drops[1].z > 0.0)
                 || (inst.drops[2].z > 0.0) || (inst.drops[3].z > 0.0);
    bool hasBlob  = (inst.blob_params.y > 0.0) && (inst.blob_rect.z > 0.0) && (inst.blob_rect.w > 0.0);

    // 支持速度果冻弹性拉伸（stretch_x, stretch_y）
    vec2 stretch = max(inst.misc.yz, vec2(0.25));
    vec2 p = vLocalPos / stretch;
    float dist = evalShape(p, inst, halfSize, hasDrops, hasBlob);

    float shortSide = max(min(halfSize.x, halfSize.y) * 2.0, 1.0);
    float refH = clamp(shortSide, 1.0, 108.0);
    float scale = max(refH / 120.0, 0.22);

    float press = clamp(inst.optics.w, 0.0, 1.0);
    float bevelRatio = (inst.optics.z > 0.01) ? inst.optics.z : 0.42;
    float bevelBase = refH * bevelRatio;
    float minBevel = min(refH * 0.36, 6.0);
    float bevel = max(max(mix(bevelBase, min(refH * 0.52, bevelBase * 1.23), press), minBevel), 1.0);

    float frost = clamp(inst.surface_fx.x, 0.0, 1.0);
    float innerScale = inst.surface_fx.y;
    float rimIntensity = inst.surface_fx.z;
    float causticStrength = inst.surface_fx.w;

    float ny = clamp(p.y / max(halfSize.y, 1.0), -1.0, 1.0);
    float nx = clamp(p.x / max(halfSize.x, 1.0), -1.0, 1.0);

    // 1. 双层垂直偏移软投影（仅在玻璃主体外侧/边缘 dist > -4*scale 计算，主体内部跳过 2 次 SDF 评估）
    float shadowBleed = max(inst.extra.z, 0.0);
    float shadowAlphaOut = 0.0;
    if (shadowBleed > 0.0 && inst.extra.w > 0.0 && dist > -4.0 * scale) {
        float shadowSoft = max(shadowBleed * 0.78, 14.0 * scale) * mix(0.65, 1.0, press);
        float shadowOffset = 22.0 * scale * mix(0.50, 1.0, press);
        float vFade = smoothstep(-0.1, 0.9, ny) * 0.92 + 0.08;
        float outside = smoothstep(-4.0 * scale, 14.0 * scale, dist);
        float dNear = evalShape(p - vec2(0.0, shadowOffset), inst, halfSize, hasDrops, hasBlob);
        float dFar  = evalShape(p - vec2(0.0, shadowOffset * 1.6), inst, halfSize, hasDrops, hasBlob);
        float nearSh = 1.0 - smoothstep(-6.0 * scale, shadowSoft, dNear);
        float farSh  = 1.0 - smoothstep(-10.0 * scale, shadowSoft * 1.5, dFar);
        float sh = clamp((nearSh + farSh) * inst.extra.w * vFade * outside, 0.0, 0.85);
        shadowAlphaOut = 1.0 - dim1(1.0 - sh);
    }

    vec4 outsideCol = vec4(0.0, 0.0, 0.0, shadowAlphaOut);

    float aa = max(fwidth(dist), 0.75);
    float mask = 1.0 - smoothstep(-aa, aa, dist);
    if (mask <= 0.0005) {
        if (shadowAlphaOut <= 0.001) {
            discard;
        }
        fragColor = outsideCol;
        return;
    }

    // 2. 凸面穹顶 3D 法线与对称外法向量（中心差分彻底消除 18–28px 小控件单侧偏移导致的圆角光影不对称）
    float e = clamp(0.75 * scale, 0.35, 0.85);
    float distXp = evalShape(p + vec2(e, 0.0), inst, halfSize, hasDrops, hasBlob);
    float distXm = evalShape(p - vec2(e, 0.0), inst, halfSize, hasDrops, hasBlob);
    float distYp = evalShape(p + vec2(0.0, e), inst, halfSize, hasDrops, hasBlob);
    float distYm = evalShape(p - vec2(0.0, e), inst, halfSize, hasDrops, hasBlob);
    float h   = domeHeightFromDist(dist, bevel);
    float hXp = domeHeightFromDist(distXp, bevel);
    float hXm = domeHeightFromDist(distXm, bevel);
    float hYp = domeHeightFromDist(distYp, bevel);
    float hYm = domeHeightFromDist(distYm, bevel);
    vec2 gradH = vec2(hXp - hXm, hYp - hYm) / (2.0 * e);
    vec3 normal = normalize(vec3(-gradH * 42.0 * scale, 1.0));

    vec2 rawDir = vec2(distXp - distXm, distYp - distYm);
    float dirLen = length(rawDir);
    vec2 dir = (dirLen > 1e-5) ? (rawDir / dirLen) : vec2(0.0, -1.0);

    float depth = clamp(1.0 - h, 0.0, 1.0);
    float edge = 1.0 - smoothstep(0.0, bevel * 0.42, -dist);

    // 解包材质整数位（0=Clear, 1=Tinted, 2=Bezel）与玻璃夹层深度系数 innerDepth ∈ [0.0, 0.95]
    float modeF = floor(inst.optics.x + 1e-4);
    float innerDepth = clamp(inst.optics.x - modeF, 0.0, 0.95);
    bool isTinted = (modeF >= 0.5) && (modeF < 1.5);
    bool isBezel  = modeF >= 1.5;
    vec3 glass;
    vec2 bgBend = vec2(0.0);
    float bgRefractMax = 0.0;
    float bgMag = 0.0;
    float bgSplit = 0.0;
    float topScale = smoothstep(14.0, 44.0, shortSide);

    if (isBezel) {
        // 3C. Glisse Bezel 光学厚倒角模型（v3.4 / Carousel 端缘厚玻璃）：
        // pull = effRefract * (1 - sqrt((2 - x) * x))，配合 7-Tap 连续光谱色散消除彩边断层
        float mag = max(inst.params.w, 0.0);
        vec2 magPos = centerPx + vLocalPos / (1.0 + mag * (1.0 - edge));
        float bx = clamp(-dist / max(bevel, 1.0), 0.0, 1.0);
        float effRefract = min(inst.params.z, shortSide * 0.48);
        vec2 bend = -dir * effRefract * (1.0 - sqrt(max(0.0, (2.0 - bx) * bx)));
        float split = max(inst.optics.y, 0.0) * 0.55;
        float rawLod = mix(inst.params.x, inst.params.y, pow(edge, 1.2));
        bgBend = bend;
        bgRefractMax = effRefract;
        bgMag = mag;
        bgSplit = split;

        vec3 bg;
        if (split > 0.002 && length(bend) > 0.35) {
            if (pc.uSharpBicubic >= 0.5) {
                bg = sampleDispersed7(magPos, bend, split, rawLod);
            } else {
                float rCh = sampleBackdropFast(pxToUv(magPos + bend * (1.0 + split)), rawLod).r;
                float gCh = sampleBackdropFast(pxToUv(magPos + bend), rawLod).g;
                float bCh = sampleBackdropFast(pxToUv(magPos + bend * (1.0 - split)), rawLod).b;
                bg = vec3(rCh, gCh, bCh);
            }
        } else {
            bg = sampleBackdrop(pxToUv(magPos + bend), rawLod);
        }
        bg = adjustSaturationAndRollOff(bg, inst.extra.x, inst.extra.y);
        float top = ((1.0 - smoothstep(-0.05, 0.75, ny)) * (1.0 - nx * 0.12) * (0.07 + 0.07 * topScale) + 0.01) * (1.0 - frost);
        bg *= dim3(1.0 - vec3(1.0, 1.0, 0.72) * top);
        glass = mix(bg, inst.tint.rgb, inst.tint.a);
    } else if (!isTinted) {
        // 3A. Clear 通透水晶材质：中心凸透镜放大（Tabs/Slider/Switch）+ 物理限幅边缘弯曲折射 + 7-Tap 连续色散
        // 限幅 effRefract <= 0.44 * shortSide，防止大折射率小胶囊光线越过中轴线折叠产生反向重影与 1px 锯齿压缩
        float mag = max(inst.params.w, 0.0);
        vec2 magPos = centerPx + vLocalPos / (mag * h + 1.0);
        float effRefract = min(inst.params.z, shortSide * 0.44);
        vec2 bend = -dir * effRefract * pow(edge, 1.45);
        float split = max(inst.optics.y, 0.0) * 0.35;
        float rawLod = mix(inst.params.x, inst.params.y, pow(edge, 1.3));
        bgBend = bend;
        bgRefractMax = effRefract;
        bgMag = mag;
        bgSplit = split;

        vec3 bg;
        if (split > 0.002 && edge > 0.01) {
            if (pc.uSharpBicubic >= 0.5 && length(bend) * split > 0.25) {
                bg = sampleDispersed7(magPos, bend, split, rawLod);
            } else {
                float rCh = sampleBackdropFast(pxToUv(magPos + bend * (1.0 + split)), rawLod).r;
                float gCh = sampleBackdropFast(pxToUv(magPos + bend), rawLod).g;
                float bCh = sampleBackdropFast(pxToUv(magPos + bend * (1.0 - split)), rawLod).b;
                bg = vec3(rCh, gCh, bCh);
            }
        } else {
            bg = sampleBackdrop(pxToUv(magPos + bend), rawLod);
        }
        bg = adjustSaturationAndRollOff(bg, inst.extra.x, inst.extra.y);

        // 顶部摄影棚反射衰减（随 frost 减弱：静息磨砂胶囊无顶暗；清澈小控件按比例收敛防顶灰）
        float top = ((1.0 - smoothstep(-0.05, 0.75, ny)) * (1.0 - nx * 0.12) * (0.09 + 0.09 * topScale) + 0.015) * (1.0 - frost);
        bg *= dim3(1.0 - vec3(1.0, 1.0, 0.72) * top);

        // 静息磨砂胶囊中心→边缘立体渐变（对齐 tokens.ts frostCenter -> frostEdge：浅色 #f9fafc→#e2e4e9，深色 #2a2c31→#1c1d21）
        vec3 frostTint = mix(inst.tint.rgb, inst.tint.rgb * 0.78, edge * frost * 0.75);
        glass = mix(bg, frostTint, inst.tint.a);
    } else {
        // 3B. Tinted 彩色实体透光玻璃（刻意保留原生合成器优势：真实底层模糊折射透边）
        float effRefract = min(inst.params.z * 0.5, shortSide * 0.25);
        vec2 bend = -dir * effRefract * pow(edge, 1.5);
        float tintedRawLod = max(inst.params.y, 1.4);
        bgBend = bend;
        bgRefractMax = effRefract;
        bgMag = max(inst.params.w, 0.0);
        bgSplit = max(inst.optics.y, 0.0) * 0.28;
        vec3 bg = sampleBackdropFast(pxToUv((centerPx + vLocalPos) + bend), tintedRawLod);
        glass = mix(bg, inst.tint.rgb, 1.0 - edge * 0.22);
        float top = (1.0 - smoothstep(-0.05, 0.75, ny)) * (1.0 - nx * 0.12) * (0.09 + 0.09 * topScale) + 0.015;
        glass *= dim3(1.0 - vec3(1.0, 1.0, 0.72) * top);
    }

    // 3.5 「玻璃夹层」深度折射内嵌图标层（uInnerContent）：
    // - 严格位于背景磨砂折射之后、顶层内暗槽/菲涅尔反射/边缘高光/按压白光之前；
    // - 按夹层深度系数 k ∈ (0.3, 0.7) 计算较浅折射偏移 b_inner = k * b_monotone、成比例放大与轻微 3D 视差，
    //   直接从全分辨率清晰透明纹理 uInnerContent 采样（不进 13-Tap 模糊金字塔），并在边缘附带微弱 R/G/B 色散；
    // - 单调无折叠保护：玻璃内嵌夹层距前表面仅深 k·thickness，焦散焦点位于夹层后方，因此将基振幅预限幅在
    //   bevel 有效带宽的 0.56× 以内再乘 innerDepth，确保对任意 k ∈ (0, 0.95] 映射雅可比 f'(d) > 0 严格单调，
    //   同时完整保留 b_inner ∝ k 的线性深度比例（杜绝大卡片/竖排按钮组边缘拉出重影与反向拖尾）。
    if (pc.uHasInner >= 0.5 && innerDepth > 0.001) {
        float edgeW = max(bevel * 0.42, 1.0);
        float maxFullRefract = isBezel ? max(bevel * 0.34, 2.5) : max(edgeW * 0.56, 2.5);
        float innerAmp = min(bgRefractMax, maxFullRefract) * innerDepth;
        float innerRatio = (bgRefractMax > 1e-4) ? (innerAmp / bgRefractMax) : 0.0;
        vec2 innerBend = bgBend * innerRatio;
        float innerMag = bgMag * innerDepth;
        vec2 innerMagPos = isBezel
            ? (centerPx + vLocalPos / (1.0 + innerMag * (1.0 - edge)))
            : (centerPx + vLocalPos / (innerMag * h + 1.0));
        // 轻微物理视差：光标移动时内嵌图标随深度 k 产生 0..2px 立体景深位移（无光标测试时 uLightMix=0 严格归零）
        vec2 parallax = clamp((centerPx - pc.uPointerPos) / max(pc.uScreenSize.x, 1.0), vec2(-0.5), vec2(0.5))
            * (innerDepth * 3.2 * scale * clamp(pc.uLightMix, 0.0, 1.0));
        vec2 innerBasePx = innerMagPos + innerBend + parallax;
        float innerSplit = bgSplit * (0.45 + 0.55 * innerDepth);

        if (innerSplit > 0.002 && length(innerBend) > 0.25) {
            // 边缘微弱光谱色散（按通道精确 Premultiplied Alpha 透射混合，无黑边晕圈）
            vec4 sr = sampleInnerContentPx(innerBasePx + innerBend * innerSplit);
            vec4 sg = sampleInnerContentPx(innerBasePx);
            vec4 sb = sampleInnerContentPx(innerBasePx - innerBend * innerSplit);
            glass.r = glass.r * (1.0 - sr.a) + sr.r;
            glass.g = glass.g * (1.0 - sg.a) + sg.g;
            glass.b = glass.b * (1.0 - sb.a) + sb.b;
        } else {
            vec4 innerCol = sampleInnerContentPx(innerBasePx);
            if (innerCol.a > 0.001) {
                glass = glass * (1.0 - innerCol.a) + innerCol.rgb;
            }
        }
    }

    // 4. 三层内侧暗槽阴影（Inner Shading Trough）
    float up    = clamp(-dir.y, 0.0, 1.0);
    float right = clamp( dir.x, 0.0, 1.0);
    float left  = clamp(-dir.x, 0.0, 1.0);
    float down  = clamp( dir.y, 0.0, 1.0);

    float baseInner = (shortSide <= 96.0) ? 0.105 : 0.055;
    float innerStrength = baseInner * innerScale * (1.0 - frost);
    if (innerStrength > 0.001) {
        float innerBand = smoothstep(bevel * -0.19, bevel * -0.024, dist);
        glass *= dim1(1.0 - innerBand * (up + left * 0.6 + right * 0.3 + down * 0.15) * innerStrength * 2.2);

        float deepBand = smoothstep(bevel * -0.73, bevel * -0.13, dist);
        glass *= dim1(1.0 - deepBand * left * innerStrength * 2.0);

        float hx = (dist + bevel * 0.45) / max(bevel * 0.26, 1e-3);
        float ring = exp(-hx * hx);
        glass *= dim1(1.0 - ring * (right * 0.9 + up * 0.5 + left * 0.4 + down * 0.3) * innerStrength * 1.5);
    }

    // 5. 锐利内高光线 + 6次幂菲涅尔 + 光标追光偏转 + 实时 MIRROR 周边环境倒影（对齐 engine.ts:1629-1652）
    if (rimIntensity > 0.001) {
        float fresnel = pow(clamp(1.0 - normal.z, 0.0, 1.0), 6.0);
        float rimW = clamp(shortSide * 0.042, 0.68, 1.25);
        float rimLine = 1.0 - smoothstep(0.0, rimW * 1.45, abs(dist + rimW * 1.35));
        float fall = exp(-(p.y / max(30.0 * scale, 8.0)) * (p.y / max(30.0 * scale, 8.0)));
        float studio = right * right * fall * 0.90 + down * down * 0.22 + left * left * 0.55 + up * up * 0.32;

        vec2 toPtr = pc.uPointerPos - centerPx;
        vec2 lightDir = (dot(toPtr, toPtr) > 1.0) ? normalize(toPtr) : normalize(vec2(-0.6, -0.8));
        float lightCos = dot(dir, lightDir);
        float facing = clamp(lightCos, 0.0, 1.0);
        float away   = clamp(-lightCos, 0.0, 1.0);
        float aimed  = facing * facing * 0.90 + away * away * 0.55;
        float lean   = clamp(pc.uLightMix, 0.0, 1.0) * 0.40;
        float rimDir = mix(studio, aimed, lean);
        float front  = mix(right, facing, lean);
        float back   = mix(left, away, lean);

        // 实时 MIRROR 曲面镜边缘倒影：复用合成器全局 uBackdropMip（全档位可用；低功耗/软件档降为 2-tap），
        // 深色玻璃面对彩色邻居自动映衬柔和环境彩边、面对更暗邻居自动压暗边缘，纯色底 differs == 0 零杂色。
        vec3 rimCol = vec3(1.0);
        if (!isTinted && frost < 0.6) {
            float mirrorReach = clamp(shortSide * 0.55, 24.0, 96.0);
            float mirrorDepth = max(1.0, 0.58 * min(min(halfSize.x, halfSize.y), mirrorReach));
            float into = clamp(-dist / mirrorDepth, 0.0, 1.0);
            if (into < 1.0) {
                float look = mirrorReach * (1.0 - into);
                vec2 rimAt = centerPx + p - dir * dist;
                float insideMax = min(halfSize.x, halfSize.y);
                float envLod = max(2.2 + pc.uMipLodBias, 0.5);
                vec3 seen = vec3(0.0);
                vec3 under = vec3(0.0);
                if (pc.uSharpBicubic >= 0.5) {
                    const float W[3] = float[3](0.25, 0.35, 0.40);
                    for (int i = 0; i < 3; i++) {
                        float ahead = look * (0.4 + 0.3 * float(i));
                        seen  += textureLod(uBackdropMip, pxToUv(rimAt + dir * ahead), envLod).rgb * W[i];
                        under += textureLod(uBackdropMip, pxToUv(rimAt - dir * min(ahead, insideMax)), envLod).rgb * W[i];
                    }
                } else {
                    float a0 = look * 0.50;
                    float a1 = look * 0.95;
                    seen  = textureLod(uBackdropMip, pxToUv(rimAt + dir * a0), envLod).rgb * 0.45
                          + textureLod(uBackdropMip, pxToUv(rimAt + dir * a1), envLod).rgb * 0.55;
                    under = textureLod(uBackdropMip, pxToUv(rimAt - dir * min(a0, insideMax)), envLod).rgb * 0.45
                          + textureLod(uBackdropMip, pxToUv(rimAt - dir * min(a1, insideMax)), envLod).rgb * 0.55;
                }

                // 背光侧与底缘反光吸收邻居色相（对齐 engine.ts:1632-1633：down*0.60, back*0.85）
                float seenMax = max(max(seen.r, seen.g), seen.b);
                vec3 bounce = mix(vec3(1.0), seen / max(seenMax, 1e-3), smoothstep(0.08, 0.5, seenMax));
                rimCol = mix(vec3(1.0), bounce, down * 0.60);
                rimCol = mix(rimCol, bounce * 0.60, back * 0.85);

                // 邻居与玻璃下方底色差分（深色底增强映衬增益至 0.85，浅色底保持优雅 0.55）
                vec3 differs = (seen - under) * 1.8;
                float rawMuch = max(max(abs(differs.r), abs(differs.g)), abs(differs.b));
                vec3 hue = differs / max(rawMuch, 1e-4);
                float much = min(rawMuch, 1.0);
                float underL = dot(under, vec3(0.2126, 0.7152, 0.0722));
                float darkAdaptiveGain = mix(0.85, 0.55, smoothstep(0.18, 0.65, underL));
                float mirrorWeight = clamp((1.0 - frost) / 0.4, 0.0, 1.0) * clamp(rimIntensity / 0.55, 0.0, 1.0);
                float band = (1.0 - into) * 0.70 * smoothstep(0.0, rimW * 1.8, -dist);
                float mirror = min(max(rimLine, band), 1.0) * much * mirrorWeight * darkAdaptiveGain;
                glass *= 1.0 - max(-hue, 0.0) * mirror * 0.65;
                glass += max(clamp(under + hue, 0.0, 1.0) - glass, 0.0) * mirror;
            }
        }

        glass += rimCol * (rimLine * rimDir * rimIntensity + fresnel * front * 0.12 * (rimIntensity / 0.58));

        float toDiag = abs(dir.x + dir.y);
        float diagWidth = clamp(shortSide * 0.045, 0.72, 1.22);
        float along = max(-dist, 0.0) / (diagWidth * sqrt(max(1.0, toDiag)));
        if (along < 1.0) {
            float diagStrength = (isBezel ? 0.34 : 0.26) * smoothstep(14.0, 36.0, shortSide) + 0.08;
            glass = mix(glass, vec3(1.0), diagStrength * (1.0 - frost * 0.7) * pow(min(1.0, toDiag), 1.5) * (1.0 - pow(along, 1.5)));
        }
    }

    // 6. 按压点径向白光注入（按玻璃下方真实背景亮度 pageL 连续压暗 0.16..0.30，对齐 engine.ts:505, 2396）+ 整体按压柔光
    if (inst.misc.w > 0.001) {
        float gL = max(dot(glass, vec3(0.2126, 0.7152, 0.0722)), 1e-4);
        glass *= pow(gL, 1.0 / (1.0 + inst.misc.w)) / gL;
    }
    if (inst.light.w > 0.001) {
        float pageLod = max(3.2 + pc.uMipLodBias, 0.5);
        vec3 pageRgb = textureLod(uBackdropMip, pxToUv(centerPx), pageLod).rgb;
        float pageL = dot(pageRgb, vec3(0.2126, 0.7152, 0.0722));
        float pageFactor = mix(0.16, 0.30, smoothstep(0.25, 0.60, pageL)) / 0.30;
        float white = inst.light.w * pageFactor * max(1.0 - length(p - inst.light.xy) / max(inst.light.z, 1.0), 0.0);
        glass = mix(glass, vec3(1.0), clamp(white, 0.0, 1.0));
    }

    // 7. 底部内缘暖色焦散光
    if (causticStrength > 0.001) {
        glass += vec3(1.0, 0.92, 0.86) * smoothstep(0.72, 0.98, depth) * down * causticStrength;
    }

    // 8. 可选极细边缘描边（Input / Search / Outline Button）
    if (inst.misc.x > 0.01 && inst.outline_rgba.a > 0.001) {
        float outLine = smoothstep(-inst.misc.x - aa, -inst.misc.x + aa, dist);
        glass = mix(glass, inst.outline_rgba.rgb, outLine * inst.outline_rgba.a);
    }

    vec4 body = vec4(clamp(glass, 0.0, 1.0), 1.0);
    fragColor = mix(outsideCol, body, mask);
}
