#version 460
layout(location=0) in vec4 i; layout(location=1) in vec2 t; layout(location=0) out vec4 c;
layout(binding=0) uniform sampler2D tex;
void main() { c = i * texture(tex, t); }
