#version 460
layout(location=0) in vec3 n; layout(location=1) in vec2 t; layout(location=0) out vec4 c; layout(location=1) out vec4 c2;
layout(std140,binding=0) uniform V { mat4 vp; vec4 x[28]; } v; layout(std140,binding=1) uniform M { mat4 m; vec4 c[12]; } m;
layout(binding=0) uniform sampler2D a[6];
void main(){ vec4 s=vec4(0); s+=texture(a[0],t)+texture(a[1],t*2.0)+texture(a[2],t*3.0)+texture(a[3],t)+texture(a[4],t)+texture(a[5],t); c=s/6.0*m.c[1]+v.x[2]; c2=vec4(n,1); }
