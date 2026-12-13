#version 450

layout(set = 0, binding = 0) uniform sampler2D uSurfaceTex;

layout(location = 0) in vec2 vUv;
layout(location = 1) flat in vec2 vUvScale;
layout(location = 0) out vec4 fragColor;

void main() {
    // 当复用的后备纹理容量大于当前活动内容尺寸时，将采样坐标半像素内缩钳制在有效内容区，避免边缘渗色
    vec2 halfTexel = 0.5 / max(vec2(textureSize(uSurfaceTex, 0)), vec2(1.0));
    vec2 maxUv = max(vUvScale - halfTexel, vec2(0.0));
    vec2 safeUv = clamp(vUv, halfTexel, max(maxUv, halfTexel));
    // Wayland wl_shm ARGB8888 纹理按 Premultiplied Alpha 约定输出，匹配 ONE / ONE_MINUS_SRC_ALPHA 混合
    fragColor = texture(uSurfaceTex, safeUv);
}
