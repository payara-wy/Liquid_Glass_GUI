#version 450

// GlassSweep Dynamic Particle Fragment Shader — 柔和晶亮微粒（预乘 Alpha）

layout(location = 0) in vec2 vLocal;
layout(location = 1) in vec3 vColor;
layout(location = 2) in float vAlpha;
layout(location = 3) in float vIsLight;

layout(location = 0) out vec4 fragColor;

void main() {
    float r = length(vLocal);
    if (r >= 1.0 || vAlpha <= 0.004) {
        discard;
    }
    float disc = smoothstep(1.0, 0.14, r);
    float core = exp(-r * r * 5.2);
    float a = clamp(vAlpha * (disc * 0.62 + core * 0.52), 0.0, 1.0);
    if (a <= 0.004) {
        discard;
    }
    // 暗页微粒芯提亮为晶体白，亮页微粒芯偏浓饱和避免泛白
    vec3 coreTarget = mix(vec3(1.0), vColor * 0.45, vIsLight);
    vec3 col = clamp(mix(vColor, coreTarget, core * 0.48), 0.0, 1.0);
    fragColor = vec4(col * a, a);
}
