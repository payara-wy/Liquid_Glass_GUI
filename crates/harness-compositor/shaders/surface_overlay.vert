#version 450

layout(push_constant) uniform OverlayPush {
    vec2 uScreenSize;
    vec2 uOrigin;
    vec2 uSize;
    vec2 uUvScale;
} pc;

layout(location = 0) out vec2 vUv;
layout(location = 1) flat out vec2 vUvScale;

const vec2 QUAD[4] = vec2[4](
    vec2(0.0, 0.0),
    vec2(1.0, 0.0),
    vec2(0.0, 1.0),
    vec2(1.0, 1.0)
);

void main() {
    vec2 uv = QUAD[gl_VertexIndex];
    vec2 posPx = pc.uOrigin + uv * pc.uSize;
    vec2 ndc = (posPx / pc.uScreenSize) * 2.0 - 1.0;
    gl_Position = vec4(ndc, 0.0, 1.0);
    vec2 uvScale = clamp(pc.uUvScale, vec2(0.0001), vec2(1.0));
    vUv = uv * uvScale;
    vUvScale = uvScale;
}
