#version 460
layout(location=0) in vec4 i; layout(location=0) out vec4 c;
void main() { c = i; if (i.r > 0.9) discard; }
