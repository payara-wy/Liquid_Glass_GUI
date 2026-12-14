#version 450

// GlassSweep & GlassGather — Vulkan 1.3 单 Pass 全屏四色液态折射波 + 页面引力倾斜/涟漪着色器
// 复用共享 13-Tap BackdropMipPyramid；灵感参考 Jakub Antalik Distortion Waves / glimm / bilalgursen/liquid-glass (MIT)

layout(set = 0, binding = 0) uniform sampler2D uBackdropMip;
layout(set = 0, binding = 1) uniform sampler2D uPrevFrame;

layout(push_constant) uniform WavePush {
    vec2 uScreenSize;
    vec2 uOriginPx;
    float uProgress;     // [0..1] 波峰推进进度（mode=5 时为外扩涟漪线性相位 k）
    float uLean;         // [0..1] 页面向起点的引力倾斜强度（Gather / pullPage）
    uint uOriginMode;    // 低字节 0..5；0x100=亮页；0x200=捕获旧帧；0x400=双内容波浪翻面；0x800=动态微粒；0xF000=7色调色板ID
    float uMipLodBias;   // Full-Mip=0.0, Half-Mip=-1.0（保持物理模糊半径完全一致）
    vec4 uColor0;        // deep (波尾深色；alpha 用作可选 dusk 暗化强度)
    vec4 uColor1;        // vivid (波腹高饱和)
    vec4 uColor2;        // light (波前亮色)
    vec4 uColor3;        // pale (波缘晶体高光)
} pc;

layout(location = 0) in vec2 vUv;
layout(location = 0) out vec4 fragColor;

float hash21(vec2 p) {
    p = fract(p * vec2(123.34, 456.21));
    p += dot(p, p + 45.32);
    return fract(p.x * p.y);
}

vec3 sampleSevenStops(const vec3 stops[7], float t) {
    float x = fract(t) * 7.0;
    int i0 = int(floor(x)) % 7;
    int i1 = (i0 + 1) % 7;
    float f = fract(x);
    return mix(stops[i0], stops[i1], f * f * (3.0 - 2.0 * f));
}

// 1:1 对齐 glass-wave-model.ts 5 套 7 色调色板 + ahead / behind 双色缘（暗色 & 亮色两套）
void evalPalette7(uint pid, float isLight, float phase, out vec3 bandCol, out vec3 aheadCol, out vec3 behindCol) {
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
        bandCol   = mix(sampleSevenStops(D, phase), sampleSevenStops(L, phase), isLight);
        aheadCol  = mix(vec3(1.000, 0.478, 0.714), vec3(0.882, 0.227, 0.533), isLight);
        behindCol = mix(vec3(0.353, 0.745, 1.000), vec3(0.125, 0.471, 0.910), isLight);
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
        bandCol   = mix(sampleSevenStops(D, phase), sampleSevenStops(L, phase), isLight);
        aheadCol  = mix(vec3(0.769, 1.000, 0.471), vec3(0.267, 0.722, 0.149), isLight);
        behindCol = mix(vec3(0.000, 0.588, 0.275), vec3(0.000, 0.518, 0.267), isLight);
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
        bandCol   = mix(sampleSevenStops(D, phase), sampleSevenStops(L, phase), isLight);
        aheadCol  = mix(vec3(0.588, 0.902, 1.000), vec3(0.133, 0.604, 0.894), isLight);
        behindCol = mix(vec3(0.118, 0.275, 0.863), vec3(0.094, 0.243, 0.769), isLight);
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
        bandCol   = mix(sampleSevenStops(D, phase), sampleSevenStops(L, phase), isLight);
        aheadCol  = mix(vec3(1.000, 0.863, 0.471), vec3(0.910, 0.604, 0.125), isLight);
        behindCol = mix(vec3(0.784, 0.235, 0.627), vec3(0.690, 0.173, 0.557), isLight);
    } else {
        // pid == 5u: mono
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
        bandCol   = mix(sampleSevenStops(D, phase), sampleSevenStops(L, phase), isLight);
        aheadCol  = mix(vec3(1.000, 1.000, 1.000), vec3(0.306, 0.322, 0.361), isLight);
        behindCol = mix(vec3(0.627, 0.647, 0.706), vec3(0.541, 0.557, 0.588), isLight);
    }
}

// 16-tap 黄金角圆盘柔焦采样（对齐 glass-gather.ts `soft(p, r)`；Half-Mip / 软件档自适应 8-tap）
vec3 sampleGatherTex(vec2 uv, float lod, bool useFullScene) {
    return useFullScene
        ? textureLod(uPrevFrame, uv, 0.0).rgb
        : textureLod(uBackdropMip, uv, lod).rgb;
}

vec3 sampleGoldenDisk(vec2 pPx, float rPx, float mipBias, bool useFullScene) {
    vec2 uv0 = clamp(pPx / pc.uScreenSize, vec2(0.001), vec2(0.999));
    if (rPx <= 0.35) {
        return sampleGatherTex(uv0, 0.0, useFullScene);
    }
    int taps = (mipBias < -0.5) ? 8 : 16;
    float fTaps = float(taps);
    float lod = useFullScene ? 0.0 : max(log2(max(rPx * 0.28, 1.0)) + mipBias, 0.0);
    vec3 acc = vec3(0.0);
    for (int i = 0; i < 16; ++i) {
        if (i >= taps) break;
        float fi = float(i) + 0.5;
        float a = fi * 2.3999632;
        float rad = sqrt(fi / fTaps) * rPx;
        vec2 sp = clamp((pPx + vec2(cos(a), sin(a)) * rad) / pc.uScreenSize, vec2(0.001), vec2(0.999));
        acc += sampleGatherTex(sp, lod, useFullScene);
    }
    return acc / fTaps;
}

void main() {
    vec2 px = vUv * pc.uScreenSize;
    vec2 norm = vUv;
    float prog = clamp(pc.uProgress, 0.0, 1.0);
    float lean = clamp(pc.uLean, 0.0, 2.0);
    float dusk = clamp(pc.uColor0.a, 0.0, 0.35);

    uint mode = pc.uOriginMode & 0xFFu;
    float isLight = ((pc.uOriginMode & 0x100u) != 0u) ? 1.0 : 0.0;
    // Distortion Waves 2026-12-10 亮色表面专属系数（colour×0.6, blur×0.35, trail×0.5，波缘细线与微粒改近黑）
    float lightColour = mix(1.0, 0.60, isLight);
    float lightBlur   = mix(1.0, 0.35, isLight);
    float lightTrail  = mix(1.0, 0.50, isLight);
    vec3 accentInk    = mix(vec3(1.0), vec3(0.05), isLight);

    // Mode 5: Page Gather / Lean-in + 16-tap Golden-Angle Blur Disk + Decelerating Pure-Refraction Ripple
    // 1:1 对齐 glass-gather.ts（零自发光蓝光、纯折射 + 细微 ±2px R/B 边缘色散 + 可选远处 dusk）
    if (mode == 5u) {
        bool useFullScene = (pc.uOriginMode & 0x400u) != 0u;
        vec2 d = px - pc.uOriginPx;
        float dist = length(d);
        vec2 dir = (dist > 1.0) ? (d / dist) : vec2(0.0, 1.0);
        float minDim = min(pc.uScreenSize.x, pc.uScreenSize.y);
        float scale = max(minDim / 900.0, 0.5);
        float span = 420.0 * scale;

        float d00 = length(pc.uOriginPx);
        float d10 = length(pc.uOriginPx - vec2(pc.uScreenSize.x, 0.0));
        float d01 = length(pc.uOriginPx - vec2(0.0, pc.uScreenSize.y));
        float d11 = length(pc.uOriginPx - pc.uScreenSize);
        float maxCorner = max(max(d00, d10), max(d01, d11));
        float reach = max(maxCorner, span) * 1.15;

        // 1. 收拢场：near = exp(-dist / (0.45 * span))，像素向起点牵拉 + 柔和聚拢雾化
        float near = exp(-dist / max(0.45 * span, 1.0));
        vec2 movePx = d * (lean * 0.16 * near);
        float blurPx = 16.0 * scale * lean * near * lightBlur;

        // 2. 外扩减速涟漪：front = (0.08 + 0.92 * (1 - (1 - k)^2.4)) * reach
        float since = prog * 1.10;
        float front = (0.08 + 0.92 * (1.0 - pow(1.0 - prog, 2.4))) * reach;
        float ring = (prog > 0.001)
            ? pow(1.0 - prog, 1.2) * smoothstep(0.0, 0.14, since) * smoothstep(0.0, 0.12, since)
            : 0.0;
        float uWidth = max(reach / (2.0 * sqrt(28.0)), 1.0);
        float u = (dist - front) / uWidth;
        float crest = exp(-u * u);
        float trough = exp(-pow((u + 2.6) / 1.4, 2.0));
        float within = 1.0 - smoothstep(0.6 * reach, reach, dist);

        movePx -= dir * ((crest * 22.0 - trough * 8.0) * ring * scale * within);
        blurPx += 14.0 * scale * ring * exp(-pow((u * 0.5 + 0.2) / 0.9, 2.0)) * lightBlur * within;

        float shown = smoothstep(0.2, 1.2, length(movePx) + blurPx);
        float duskAmt = clamp(dusk * lean * (0.35 + 0.65 * (1.0 - near)), 0.0, 0.35);
        if (shown <= 0.002 && duskAmt <= 0.002) {
            discard;
        }
        // 纯远处压暗快路径：零额外纹理采样、不模糊原有清晰帧缓冲
        if (shown <= 0.002) {
            fragColor = vec4(0.0, 0.0, 0.0, duskAmt);
            return;
        }

        vec2 warpedPx = px + movePx;
        vec3 refracted = sampleGoldenDisk(warpedPx, blurPx, pc.uMipLodBias, useFullScene);
        // 仅在涟漪波峰施加微弱 ±2px 真实折射 R/B 边缘分色（中性纯灰下零自发光偏色）
        float splitPx = crest * ring * 2.0 * scale * within;
        if (splitPx > 0.08) {
            float splitLod = useFullScene ? 0.0 : max(log2(max(blurPx * 0.28, 1.0)) + pc.uMipLodBias, 0.0);
            vec2 uvC = clamp(warpedPx / pc.uScreenSize, vec2(0.001), vec2(0.999));
            vec2 uvR = clamp((warpedPx + dir * splitPx) / pc.uScreenSize, vec2(0.001), vec2(0.999));
            vec2 uvB = clamp((warpedPx - dir * splitPx) / pc.uScreenSize, vec2(0.001), vec2(0.999));
            vec3 cBase = sampleGatherTex(uvC, splitLod, useFullScene);
            refracted.r += sampleGatherTex(uvR, splitLod, useFullScene).r - cBase.r;
            refracted.b += sampleGatherTex(uvB, splitLod, useFullScene).b - cBase.b;
        }

        float outAlpha = clamp(shown + duskAmt - shown * duskAmt, 0.0, 1.0);
        vec3 outPremul = clamp(refracted * (1.0 - duskAmt), 0.0, 1.0) * shown;
        fragColor = vec4(outPremul, outAlpha);
        return;
    }

    // 1. 计算有机的多瓣波前有向距离 s，以及发波前整边/中心聚拢（Gather-before-leave，v3.4.9–3.4.10）
    float s;
    vec2 waveDir;
    float edgeGatherEnv = 0.0;
    float orthoCoord = 0.0;

    if (mode == 4u) {
        // 中心环形水波（Center Ring Sweep：紧致晶透环宽 0.15*maxR，严守 2π 周期零接缝）
        vec2 d = px - pc.uOriginPx;
        float dist = length(d);
        float maxR = length(pc.uScreenSize) * 0.95;
        float ang = atan(d.y, d.x);
        orthoCoord = fract(ang / 6.2831853 + 1.0);
        float organic = (sin(ang * 3.0 + prog * 4.0) * 0.025 + cos(ang * 5.0 - prog * 3.0) * 0.014) * maxR;
        float targetR = mix(-0.08 * maxR, maxR * 1.15, prog);
        s = (dist - targetR + organic) / max(maxR * 0.15, 1.0);
        waveDir = (dist > 1.0) ? (d / dist) : vec2(0.0, 1.0);
        if (lean > 0.002) {
            float rNorm = dist / max(min(pc.uScreenSize.x, pc.uScreenSize.y) * 0.45, 1.0);
            edgeGatherEnv = exp(-rNorm * rNorm * 2.4) * lean;
        }
    } else {
        float axis;
        float ortho;
        if (mode == 0u) {
            axis = norm.y; ortho = norm.x; waveDir = vec2(0.0, 1.0);
        } else if (mode == 1u) {
            axis = 1.0 - norm.y; ortho = norm.x; waveDir = vec2(0.0, -1.0);
        } else if (mode == 2u) {
            axis = norm.x; ortho = norm.y; waveDir = vec2(1.0, 0.0);
        } else {
            axis = 1.0 - norm.x; ortho = norm.y; waveDir = vec2(-1.0, 0.0);
        }
        orthoCoord = ortho;
        // 整边发波前 0.5s 沿整条边缘内收聚光（v3.4.9：从边缘一端到另一端完整汇聚）
        if (lean > 0.002) {
            edgeGatherEnv = exp(-pow(axis / 0.18, 2.0)) * lean;
        }
        // 多频自然水波隆起（避免死板直线推进）
        float lump = 0.055 * sin(ortho * 5.4 + prog * 3.2)
                   + 0.032 * cos(ortho * 11.2 - prog * 4.6)
                   + 0.018 * sin(ortho * 18.0 + prog * 2.1);
        float front = mix(-0.18, 1.22, prog) + lump;
        s = (axis - front) / 0.18;
    }

    // 2. 波峰透镜区 + 发波前聚拢区 + 可选双内容 Theme Turn 旧帧溶解（soft = 1.2 半宽）
    bool dissolvePrev = (pc.uOriginMode & 0x400u) != 0u;
    bool hasParticles = (pc.uOriginMode & 0x800u) != 0u;
    uint paletteId = (pc.uOriginMode >> 12u) & 0xFu;

    float activeWave = (prog > 0.001) ? 1.0 : 0.0;
    float ridge = exp(-s * s * 1.75) * activeWave;
    float frontRim = exp(-(s - 0.42) * (s - 0.42) * 10.0) * activeWave;
    float backRim = exp(-(s + 0.55) * (s + 0.55) * 6.5) * activeWave;
    float trail = smoothstep(0.65, -0.55, s) * smoothstep(-2.4 * lightTrail, -0.35, s) * activeWave;
    float colorAlpha = clamp((ridge * 0.76 + trail * 0.28 + frontRim * 0.42 + edgeGatherEnv * 0.52) * lightColour, 0.0, 0.92);
    float outAlpha = clamp(max(colorAlpha, max(ridge * 0.95, edgeGatherEnv * 0.55)), 0.0, 1.0)
                   * (1.0 - smoothstep(0.95, 1.0, prog));

    // 双内容转场旧帧遮罩：Gather 阶段 100% 保持旧主题；发波后沿波峰以 soft=1.2 半宽 (-0.6..+0.6) 平滑溶解至新主题
    float oldMask = 0.0;
    if (dissolvePrev) {
        float dissolveProg = smoothstep(0.0, 0.04, prog);
        oldMask = mix(1.0, smoothstep(-0.6, 0.6, s), dissolveProg) * (1.0 - smoothstep(0.95, 1.0, prog));
    }

    if (outAlpha <= 0.002 && oldMask <= 0.002) {
        discard;
    }
    // 波前远离波峰的旧帧直通快路径：单次清晰采样 uPrevFrame，零模糊、零着色开销（支持 Gather 期间远处 dusk=0.09）
    if (dissolvePrev && outAlpha <= 0.002 && oldMask >= 0.996) {
        vec3 oldSharp = textureLod(uPrevFrame, vUv, 0.0).rgb;
        float gatherDusk = (prog <= 0.001)
            ? clamp(dusk * lean * (0.35 + 0.65 * (1.0 - edgeGatherEnv)), 0.0, 0.35)
            : 0.0;
        fragColor = vec4(oldSharp * (1.0 - gatherDusk), 1.0);
        return;
    }

    // 渐进折射畸变 + 渐进 Mip 模糊 + RGB 棱镜色散（Gather 期间向起边/圆心轻微内收牵拉）
    float gatherPullPx = edgeGatherEnv * 18.0;
    float warpPx = (ridge * 46.0 - gatherPullPx) * (1.0 - smoothstep(0.92, 1.0, prog));
    vec2 warpedPx = px - waveDir * warpPx;
    float blurLod = max(clamp((ridge * 3.4 + trail * 1.2 + edgeGatherEnv * 1.5) * lightBlur, 0.0, 4.5) + pc.uMipLodBias, 0.0);
    vec2 disp = waveDir * (ridge * 9.0 + edgeGatherEnv * 3.0);

    vec2 uvR = clamp((warpedPx + disp) / pc.uScreenSize, vec2(0.001), vec2(0.999));
    vec2 uvG = clamp(warpedPx / pc.uScreenSize, vec2(0.001), vec2(0.999));
    vec2 uvB = clamp((warpedPx - disp) / pc.uScreenSize, vec2(0.001), vec2(0.999));

    vec3 refractedNew = vec3(
        textureLod(uBackdropMip, uvR, blurLod).r,
        textureLod(uBackdropMip, uvG, blurLod).g,
        textureLod(uBackdropMip, uvB, blurLod).b
    );
    vec3 refracted = refractedNew;
    if (dissolvePrev && oldMask > 0.002) {
        vec3 refractedOld = vec3(
            textureLod(uPrevFrame, uvR, 0.0).r,
            textureLod(uPrevFrame, uvG, 0.0).g,
            textureLod(uPrevFrame, uvB, 0.0).b
        );
        refracted = mix(refractedNew, refractedOld, oldMask);
    }

    // 3. 7 色调色板 + ahead / behind 双色缘（pid 1..5 走 1:1 上游 7 色表；pid == 0 兼容自定义 4 色）
    vec3 waveCol;
    vec3 aheadCol;
    vec3 behindCol;
    if (paletteId >= 1u && paletteId <= 5u) {
        // 中心环 (mode==4) 严格保持 2π 整数周期，杜绝 ang=0 处水平色带接缝！
        float phase = (mode == 4u)
            ? fract(orthoCoord + prog * 0.65 + sin(orthoCoord * 12.5663706 + prog * 2.0) * 0.06)
            : fract(orthoCoord * 1.35 + prog * 0.65 + sin(orthoCoord * 4.2 + prog * 2.0) * 0.08);
        evalPalette7(paletteId, isLight, phase, waveCol, aheadCol, behindCol);
        // 波前融入 ahead 暖/亮缘、波后融入 behind 深/冷尾色
        waveCol = mix(waveCol, aheadCol, clamp(smoothstep(0.05, 0.70, s) * 0.55, 0.0, 0.65));
        waveCol = mix(waveCol, behindCol, clamp(smoothstep(-0.05, -0.85, s) * 0.55, 0.0, 0.65));
    } else {
        float tBand = clamp((s + 1.15) / 2.0, 0.0, 1.0);
        if (tBand < 0.35) {
            waveCol = mix(pc.uColor0.rgb, pc.uColor1.rgb, tBand / 0.35);
        } else if (tBand < 0.72) {
            waveCol = mix(pc.uColor1.rgb, pc.uColor2.rgb, (tBand - 0.35) / 0.37);
        } else {
            waveCol = mix(pc.uColor2.rgb, pc.uColor3.rgb, (tBand - 0.72) / 0.28);
        }
        aheadCol = pc.uColor2.rgb;
        behindCol = pc.uColor0.rgb;
    }
    if (edgeGatherEnv > 0.01 && prog <= 0.01) {
        waveCol = mix(behindCol, aheadCol, clamp(edgeGatherEnv, 0.0, 1.0));
    }
    // 深色页面自动降亮（S.dim = 0.78），避免深色模式色波刺眼泛白
    float darkDim = mix(0.78, 1.0, isLight);
    waveCol *= darkDim;
    aheadCol *= darkDim;
    behindCol *= darkDim;

    // 4. 静态晶粒微光（未启用真实动态微粒管线时的轻量补充）
    float spark = 0.0;
    if (!hasParticles) {
        vec2 cell = floor(px / 28.0);
        float rnd = hash21(cell);
        vec2 jitter = vec2(hash21(cell + vec2(17.3, 3.1)), hash21(cell + vec2(5.7, 29.4))) - 0.5;
        vec2 f = fract(px / 28.0) - 0.5 - jitter * 0.62;
        spark = step(0.82, rnd) * smoothstep(0.16, 0.0, length(f)) * max(ridge, edgeGatherEnv * 0.85) * 0.42;
    }

    // 5. 合成（波前 ahead 亮缘 + 波后 behind 尾缘 + 深色 S.dim 柔控 + 双内容 Theme Turn 压暗）
    float blendAmt = clamp((ridge * 0.70 + frontRim * 0.50 + backRim * 0.24 + edgeGatherEnv * 0.46) * lightColour, 0.0, 0.88);
    vec3 blended = mix(refracted, waveCol, blendAmt);
    float gatherDusk = (prog <= 0.001)
        ? clamp(dusk * lean * (0.35 + 0.65 * (1.0 - edgeGatherEnv)), 0.0, 0.35)
        : clamp(dusk * trail * 0.5, 0.0, 0.35);
    blended *= (1.0 - gatherDusk);

    vec3 rimHighlight = mix(aheadCol, accentInk, isLight * 0.52);
    float coreWhite = (1.0 - isLight) * ridge * 0.16;
    blended = mix(blended, rimHighlight, clamp(frontRim * 0.46 * lightColour, 0.0, 0.62));
    blended = mix(blended, behindCol, clamp(backRim * 0.28 * lightColour, 0.0, 0.38));
    blended += aheadCol * coreWhite;
    if (spark > 0.001) {
        blended = mix(blended, accentInk, clamp(spark * (0.45 + 0.35 * isLight), 0.0, 0.65));
    }

    float finalAlpha = dissolvePrev ? clamp(max(outAlpha, oldMask), 0.0, 1.0) : outAlpha;
    fragColor = vec4(clamp(blended, 0.0, 1.0) * finalAlpha, finalAlpha);
}
