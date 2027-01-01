#version 460
layout(location=0) in vec3 p; layout(location=1) in vec3 n; layout(location=2) in vec2 t; layout(location=3) in vec4 d;
layout(std140,binding=0) uniform V { mat4 vp; vec4 x[28]; } v; layout(std140,binding=1) uniform M { mat4 m; vec4 c[12]; } m;
layout(std140,binding=2) uniform B { vec4 b[3072]; } b;
layout(location=0) out vec3 on; layout(location=1) out vec2 ot;
void main(){ int i=int(d.x*255.0); vec3 q=p+b.b[i*3].xyz*0.01+d.yzw*0.001; gl_Position=v.vp*(m.m*vec4(q,1)); on=n+b.b[i*3+1].xyz; ot=t+m.c[3].xy; }
