#version 460
layout(location=0) out vec4 c;
void main() { vec2 p[3] = vec2[](vec2(-0.9,-0.8), vec2(0.1,-0.8), vec2(-0.4,0.3)); vec4 k[3] = vec4[](vec4(1,0,0,.6), vec4(0,1,0,.6), vec4(0,0,1,.6));
 gl_Position = vec4(p[gl_VertexID], 0, 1); c = k[gl_VertexID]; }
