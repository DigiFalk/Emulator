#version 460
layout(location=0) in vec3 n; layout(location=1) in vec2 t; layout(location=0) out vec4 c;
layout(std140, binding=0) uniform U { mat4 mvp; mat4 turn; vec4 light; } u;
layout(binding=0) uniform sampler2D tex;
void main() { float l = u.light.w + max(dot(normalize(n), normalize(u.light.xyz)), 0.0); c = vec4(texture(tex, t).rgb * l, 1); }
