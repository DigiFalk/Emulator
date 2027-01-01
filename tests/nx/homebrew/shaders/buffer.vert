#version 460
struct Row { vec4 place; vec2 middle; uint color; uint pad; };
layout(std430, binding=1) readonly buffer Rows { uint count; uint skip[3]; Row rows[]; } r;
layout(location=0) out vec4 c; layout(location=1) out vec2 t;
void main() { int n = gl_VertexID / 6, k = gl_VertexID % 6; vec2 p = vec2(k == 1 || k == 2 || k == 4 ? 1.0 : 0.0, k >= 2 && k != 3 ? 1.0 : 0.0);
 if (uint(n) >= r.count) n = 0;
 t = p; c = unpackUnorm4x8(r.rows[n].color); gl_Position = vec4(r.rows[n].middle + (p - 0.5) * r.rows[n].place.zw + r.rows[n].place.xy, 0, 1); }
