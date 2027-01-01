#version 460
layout(location=0) in vec3 pos; layout(location=1) in vec3 normal; layout(location=2) in vec2 uv;
layout(location=0) out vec3 n; layout(location=1) out vec2 t;
layout(std140, binding=0) uniform U { mat4 mvp; mat4 turn; vec4 light; } u;
void main() { gl_Position = u.mvp * vec4(pos, 1); n = mat3(u.turn) * normal; t = uv; }
