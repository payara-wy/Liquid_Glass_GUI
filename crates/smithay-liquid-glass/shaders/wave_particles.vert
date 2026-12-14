#version 450

// GlassSweep Dynamic Particle System — 64 边缘 / 89 中心环形动态微粒（1:1 对齐 glass-wave-model.ts `makeParticles` / `particleAt`）
// 全 GPU 实例化零缓冲分配：黄金比例准随机分布、FAN=0.22、BOW=0.30、起跳聚拢 + 漂移正弦摆动 + 闪烁 + 寿命衰减

layout(push_constant) uniform WavePush {
    vec2 uScreenSize;
    vec2 uOriginPx;
    float uProgress;
    float uLean;
    uint uOriginMode;
    float uMipLodBias;
    vec4 uColor0;
    vec4 uColor1;
    vec4 uColor2;
    vec4 uColor3;
} pc;

layout(location = 0) out vec2 vLocal;
layout(location = 1) out vec3 vColor;
layout(location = 2) out float vAlpha;
layout(location = 3) out float vIsLight;

const vec2 QUAD[6] = vec2[6](
    vec2(-1.0, -1.0),
    vec2( 1.0, -1.0),
    vec2(-1.0,  1.0),
    vec2(-1.0,  1.0),
    vec2( 1.0, -1.0),
    vec2( 1.0,  1.0)
);

vec3 paletteParticleColor(uint pid, uint idx7, float isLight) {
    if (pid == 1u) {
        const vec3 D[7] = vec3[7](
            vec3(1.000, 0.788, 0.082), vec3(0.494, 0.769, 1.000), vec3(0.706, 0.157, 0.902),
            vec3(0.922, 0.392, 0.627), vec3(1.000, 0.690, 0.478), vec3(0.604, 0.627, 1.000),
            vec3(0.498, 0.851, 0.933)
        );
        const vec3 L[7] = vec3[7](
            vec3(0.902, 0.596, 0.000), vec3(0.157, 0.494, 0.933), vec3(0.588, 0.141, 0.847),
            vec3(0.855, 0.243, 0.510), vec3(0.922, 0.439, 0.188), vec3(0.376, 0.408, 0.922),
            vec3(0.086, 0.635, 0.769)
        );
        return mix(D[idx7], L[idx7], isLight);
    } else if (pid == 2u) {
        const vec3 D[7] = vec3[7](
            vec3(0.208, 0.729, 0.000), vec3(0.549, 0.922, 0.353), vec3(0.000, 0.769, 0.431),
            vec3(0.745, 0.980, 0.510), vec3(0.157, 0.627, 0.235), vec3(0.431, 0.882, 0.627),
            vec3(0.353, 0.824, 0.157)
        );
        const vec3 L[7] = vec3[7](
            vec3(0.141, 0.596, 0.000), vec3(0.251, 0.690, 0.165), vec3(0.000, 0.604, 0.345),
            vec3(0.361, 0.714, 0.188), vec3(0.102, 0.533, 0.188), vec3(0.094, 0.643, 0.424),
            vec3(0.204, 0.651, 0.094)
        );
        return mix(D[idx7], L[idx7], isLight);
    } else if (pid == 3u) {
        const vec3 D[7] = vec3[7](
            vec3(0.157, 0.471, 1.000), vec3(0.353, 0.784, 1.000), vec3(0.078, 0.314, 0.784),
            vec3(0.471, 0.902, 0.941), vec3(0.235, 0.588, 1.000), vec3(0.588, 0.706, 1.000),
            vec3(0.000, 0.706, 0.863)
        );
        const vec3 L[7] = vec3[7](
            vec3(0.110, 0.376, 0.878), vec3(0.094, 0.557, 0.886), vec3(0.078, 0.259, 0.722),
            vec3(0.071, 0.620, 0.737), vec3(0.149, 0.455, 0.910), vec3(0.337, 0.455, 0.886),
            vec3(0.000, 0.533, 0.714)
        );
        return mix(D[idx7], L[idx7], isLight);
    } else if (pid == 4u) {
        const vec3 D[7] = vec3[7](
            vec3(1.000, 0.549, 0.235), vec3(1.000, 0.353, 0.471), vec3(1.000, 0.784, 0.314),
            vec3(0.941, 0.275, 0.353), vec3(1.000, 0.667, 0.471), vec3(0.863, 0.353, 0.784),
            vec3(1.000, 0.471, 0.314)
        );
        const vec3 L[7] = vec3[7](
            vec3(0.910, 0.400, 0.110), vec3(0.886, 0.220, 0.361), vec3(0.878, 0.580, 0.086),
            vec3(0.839, 0.173, 0.267), vec3(0.910, 0.463, 0.220), vec3(0.714, 0.220, 0.659),
            vec3(0.894, 0.329, 0.165)
        );
        return mix(D[idx7], L[idx7], isLight);
    } else if (pid == 5u) {
        const vec3 D[7] = vec3[7](
            vec3(0.941, 0.941, 0.961), vec3(0.784, 0.804, 0.843), vec3(1.000, 1.000, 1.000),
            vec3(0.667, 0.686, 0.745), vec3(0.882, 0.894, 0.922), vec3(0.745, 0.765, 0.804),
            vec3(0.961, 0.961, 0.980)
        );
        const vec3 L[7] = vec3[7](
            vec3(0.463, 0.478, 0.510), vec3(0.384, 0.408, 0.447), vec3(0.557, 0.573, 0.604),
            vec3(0.329, 0.345, 0.384), vec3(0.439, 0.455, 0.494), vec3(0.361, 0.376, 0.416),
            vec3(0.518, 0.533, 0.565)
        );
        return mix(D[idx7], L[idx7], isLight);
    }
    // pid == 0: 自定义 4 色回退
    float t = float(idx7) / 6.0;
    if (t < 0.333) {
        return mix(pc.uColor0.rgb, pc.uColor1.rgb, t * 3.0);
    } else if (t < 0.666) {
        return mix(pc.uColor1.rgb, pc.uColor2.rgb, (t - 0.333) * 3.0);
    }
    return mix(pc.uColor2.rgb, pc.uColor3.rgb, (t - 0.666) * 3.0);
}

void main() {
    uint mode = pc.uOriginMode & 0xFFu;
    uint pid  = (pc.uOriginMode >> 12u) & 0xFu;
    float isLight = ((pc.uOriginMode & 0x100u) != 0u) ? 1.0 : 0.0;
    float prog = clamp(pc.uProgress, 0.0, 1.0);
    float lean = clamp(pc.uLean, 0.0, 2.0);

    float fi = float(gl_InstanceIndex) + 0.5;
    // 黄金比例 / 塑数准随机序列（避免聚类与周期条纹）
    float u = fract(fi * 0.61803398875);
    float v = fract(fi * 0.75487766625);
    float w = fract(fi * 0.56984029099);

    vec2 centerPx = vec2(-1000.0);
    float alpha = 0.0;
    float twinkle = 0.75;

    if (mode == 4u) {
        // 中心环形 89 枚微粒
        float maxR = length(pc.uScreenSize) * 0.95;
        float minDim = min(pc.uScreenSize.x, pc.uScreenSize.y);
        float baseAng = u * 6.2831853 + (v - 0.5) * 0.22; // FAN = 0.22
        if (prog <= 0.001 && lean > 0.002) {
            // 发波前向圆心跳跃聚拢（gatherDots）
            float hop = abs(sin(lean * 7.5 + fi * 1.9));
            float r = (0.04 + 0.18 * v * (1.0 - 0.55 * lean)) * minDim + hop * 6.0;
            centerPx = pc.uOriginPx + vec2(cos(baseAng), sin(baseAng)) * r;
            twinkle = 0.55 + 0.45 * hop;
            alpha = clamp(lean * twinkle * 0.75, 0.0, 0.85);
        } else if (prog > 0.001) {
            float organic = (sin(baseAng * 3.0 + prog * 4.0) * 0.03
                           + cos(baseAng * 5.0 - prog * 3.0) * 0.018) * maxR;
            float targetR = mix(-0.08 * maxR, maxR * 1.15, prog) - organic;
            float life = 0.46 + 0.36 * w;
            float launchT = v * 0.22;
            float flying = max(prog - launchT, 0.0);
            float driftR = (v - 0.36) * 0.22 * maxR * (0.45 + 0.75 * w);
            float r = max(targetR - driftR, 0.0);
            float swayAng = baseAng + sin(prog * (7.0 + 6.0 * w) + fi * 1.3) * 0.055;
            centerPx = pc.uOriginPx + vec2(cos(swayAng), sin(swayAng)) * r;
            twinkle = 0.55 + 0.45 * sin(prog * (18.0 + 16.0 * w) + fi * 2.7);
            float env = smoothstep(0.0, 0.08, prog) * (1.0 - smoothstep(0.76, 0.98, prog));
            float fade = 1.0 - smoothstep(0.55 * life, life, flying);
            alpha = env * fade * twinkle * (0.62 + 0.38 * w);
        }
    } else if (mode <= 3u) {
        // 边缘横扫 64 枚微粒（BOW = 0.30 弧拱 + FAN = 0.22 扇散）
        float ortho = mix(0.03, 0.97, u);
        float bow = sin(ortho * 3.14159265) * 0.30;
        float axis = 0.0;
        float lateral = 0.0;
        if (prog <= 0.001 && lean > 0.002) {
            float hop = abs(sin(lean * 7.5 + fi * 1.7));
            axis = 0.012 + v * 0.13 * (1.0 - 0.52 * lean) + hop * 0.012;
            lateral = sin(lean * 8.0 + w * 6.28318) * 0.008;
            twinkle = 0.55 + 0.45 * hop;
            alpha = clamp(lean * twinkle * 0.75, 0.0, 0.85);
        } else if (prog > 0.001) {
            float lump = 0.055 * sin(ortho * 5.4 + prog * 3.2)
                       + 0.032 * cos(ortho * 11.2 - prog * 4.6)
                       + 0.018 * sin(ortho * 18.0 + prog * 2.1);
            float front = mix(-0.18, 1.22, prog) + lump;
            float life = 0.46 + 0.38 * w;
            float launchT = v * 0.22 + (1.0 - bow) * 0.06;
            float flying = max(prog - launchT, 0.0);
            float drift = (v - 0.36) * 0.24 * (0.50 + 0.75 * w) + flying * (0.06 + 0.12 * w);
            axis = front - drift;
            lateral = sin(prog * (8.0 + 7.0 * w) + u * 18.0) * (0.012 + 0.018 * w);
            twinkle = 0.55 + 0.45 * sin(prog * (18.0 + 16.0 * w) + fi * 2.7);
            float env = smoothstep(0.0, 0.08, prog) * (1.0 - smoothstep(0.76, 0.98, prog));
            float fade = 1.0 - smoothstep(0.55 * life, life, flying);
            alpha = env * fade * twinkle * (0.62 + 0.38 * w);
        }
        float oClamped = clamp(ortho + lateral, 0.0, 1.0);
        if (mode == 0u) {
            centerPx = vec2(oClamped * pc.uScreenSize.x, axis * pc.uScreenSize.y);
        } else if (mode == 1u) {
            centerPx = vec2(oClamped * pc.uScreenSize.x, (1.0 - axis) * pc.uScreenSize.y);
        } else if (mode == 2u) {
            centerPx = vec2(axis * pc.uScreenSize.x, oClamped * pc.uScreenSize.y);
        } else {
            centerPx = vec2((1.0 - axis) * pc.uScreenSize.x, oClamped * pc.uScreenSize.y);
        }
    }

    // 暗色页柔降亮度（S.dim），亮色页按 LIGHT.colour = 0.60 柔和着色
    alpha = clamp(alpha * mix(1.05, 0.80, isLight), 0.0, 0.96);
    if (alpha <= 0.01 || pc.uScreenSize.x < 1.0 || pc.uScreenSize.y < 1.0) {
        gl_Position = vec4(-2.0, -2.0, 0.0, 1.0);
        vLocal = vec2(0.0);
        vColor = vec3(0.0);
        vAlpha = 0.0;
        vIsLight = isLight;
        return;
    }

    float minDim = min(pc.uScreenSize.x, pc.uScreenSize.y);
    float scale = max(minDim / 900.0, 0.65);
    float radiusPx = mix(3.2, 8.6, w * w) * scale * (0.82 + 0.30 * twinkle);
    vec2 corner = QUAD[gl_VertexIndex];
    vec2 px = centerPx + corner * radiusPx;
    vec2 ndc = (px / pc.uScreenSize) * 2.0 - 1.0;

    gl_Position = vec4(ndc, 0.0, 1.0);
    vLocal = corner;
    vColor = paletteParticleColor(pid, uint(gl_InstanceIndex) % 7u, isLight) * mix(0.92, 1.0, isLight);
    vAlpha = alpha;
    vIsLight = isLight;
}
