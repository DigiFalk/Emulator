#include <math.h>
#include <string.h>
#include <stdio.h>
#include <switch.h>
#include <deko3d.h>
#include "shaders.h"
#define N 500
static DkDevice dev;
static uint32_t al(uint32_t v,uint32_t a){return (v+a-1)&~(a-1);}
static DkMemBlock block(uint32_t z,uint32_t f){DkMemBlockMaker m;dkMemBlockMakerDefaults(&m,dev,al(z,0x1000));m.flags=f;return dkMemBlockCreate(&m);}
typedef struct{float p[3],n[3],t[2];}V;
int main(void){
 DkDeviceMaker dm;dkDeviceMakerDefaults(&dm);dev=dkDeviceCreate(&dm);uint32_t ca=DkMemBlockFlags_CpuUncached|DkMemBlockFlags_GpuCached;
 DkMemBlock code=block(0x10000,ca|DkMemBlockFlags_Code),data=block(0x800000,ca),cm[2]={block(0x200000,ca),block(0x200000,ca)};
 DkImageLayoutMaker lm;DkImageLayout fl,dl,tl,gl;dkImageLayoutMakerDefaults(&lm,dev);
 lm.flags=DkImageFlags_UsageRender|DkImageFlags_UsagePresent|DkImageFlags_HwCompression;lm.format=DkImageFormat_RGBA8_Unorm;lm.dimensions[0]=1280;lm.dimensions[1]=720;dkImageLayoutInitialize(&fl,&lm);
 lm.flags=DkImageFlags_UsageRender|DkImageFlags_HwCompression;lm.dimensions[0]=640;dkImageLayoutInitialize(&gl,&lm);lm.format=DkImageFormat_Z24S8;dkImageLayoutInitialize(&dl,&lm);
 lm.flags=0;lm.format=DkImageFormat_RGBA8_Unorm;lm.dimensions[0]=lm.dimensions[1]=256;lm.mipLevels=6;dkImageLayoutInitialize(&tl,&lm);
 uint32_t fs=al(dkImageLayoutGetSize(&fl),dkImageLayoutGetAlignment(&fl)),gs=al(dkImageLayoutGetSize(&gl),dkImageLayoutGetAlignment(&gl)),ts=al(dkImageLayoutGetSize(&tl),0x10000);
 uint32_t im=DkMemBlockFlags_GpuCached|DkMemBlockFlags_Image;DkMemBlock fbs=block(2*fs,im),g=block(2*gs,im),dz=block(dkImageLayoutGetSize(&dl),im),tx=block(40*ts,im);
 DkImage fb[2],gb[2],dep,tex[40];DkImage const*li[2]={&fb[0],&fb[1]};for(int i=0;i<2;i++){dkImageInitialize(&fb[i],&fl,fbs,i*fs);dkImageInitialize(&gb[i],&gl,g,i*gs);}
 dkImageInitialize(&dep,&dl,dz,0);for(int i=0;i<40;i++)dkImageInitialize(&tex[i],&tl,tx,i*ts);
 static const int AW[6]={640,320,160,80,48,16},AH[6]={360,360,180,92,46,11};DkImage al2[6];DkMemBlock ab=block(0x200000,im);lm.flags=DkImageFlags_UsageRender;lm.mipLevels=1;for(int i=0;i<6;i++){DkImageLayout y;lm.dimensions[0]=AW[i];lm.dimensions[1]=AH[i];dkImageLayoutInitialize(&y,&lm);dkImageInitialize(&al2[i],&y,ab,0);}
 DkSwapchainMaker sm;dkSwapchainMakerDefaults(&sm,dev,nwindowGetDefault(),li,2);DkSwapchain ch=dkSwapchainCreate(&sm);
 DkQueueMaker qm;dkQueueMakerDefaults(&qm,dev);qm.flags=DkQueueFlags_Graphics;qm.commandMemorySize=0x100000;DkQueue q=dkQueueCreate(&qm);
 DkShader sh[2];char*cp=dkMemBlockGetCpuAddr(code);DkShaderMaker m;memcpy(cp,zwaar_vert,sizeof zwaar_vert);dkShaderMakerDefaults(&m,code,0);dkShaderInitialize(&sh[0],&m);
 memcpy(cp+0x8000,zwaar_frag,sizeof zwaar_frag);dkShaderMakerDefaults(&m,code,0x8000);dkShaderInitialize(&sh[1],&m);
 char*c=dkMemBlockGetCpuAddr(data);DkGpuAddr ga=dkMemBlockGetGpuAddr(data);
 /* 0: hoekpunten 200 modellen x 0x1000, 0x100000 indexen, 0x110000 wisselend 200KB, 0x150000 view, 0x160000 per voorwerp, 0x1a0000 botten, 0x200000 desc, 0x300000 textuur */
 for(int k=0;k<200;k++){V*v=(V*)(c+k*0x1000);for(int i=0;i<64;i++){v[i]=(V){{(i&7)/8.f,(i>>3)/8.f,k*.001f},{0,0,1},{(i&7)/8.f,(i>>3)/8.f}};}}
 uint16_t*ix=(uint16_t*)(c+0x100000);int z=0;for(int y=0;y<7;y++)for(int x=0;x<7;x++){int a=y*8+x;int l[6]={a,a+1,a+8,a+8,a+1,a+9};for(int i=0;i<6;i++)ix[z++]=l[i];}
 uint32_t*t=(uint32_t*)(c+0x300000);for(int i=0;i<65536;i++)t[i]=0xFF000000|i*77;
 DkCmdBufMaker bm;dkCmdBufMakerDefaults(&bm,dev);DkCmdBuf cb[2]={dkCmdBufCreate(&bm),dkCmdBufCreate(&bm)};
 DkSampler sa;dkSamplerDefaults(&sa);sa.mipFilter=DkMipFilter_Linear;sa.minFilter=sa.magFilter=DkFilter_Linear;DkSamplerDescriptor sd;dkSamplerDescriptorInitialize(&sd,&sa);memcpy(c+0x210000,&sd,sizeof sd);
 for(int i=0;i<40;i++){DkImageView w;dkImageViewDefaults(&w,&tex[i]);DkImageDescriptor d;dkImageDescriptorInitialize(&d,&w,false,false);memcpy(c+0x200000+i*sizeof d,&d,sizeof d);}
 for(int n=0;appletMainLoop();n++){
  int s=dkQueueAcquireImage(q,ch);DkCmdBuf b=cb[n&1];dkCmdBufClear(b);dkCmdBufAddMemory(b,cm[n&1],0,0x200000);
  if(!n){for(int i=0;i<40;i++){DkImageView w;dkImageViewDefaults(&w,&tex[i]);DkCopyBuf f={ga+0x300000,0,0};DkImageRect r={0,0,0,256,256,1};dkCmdBufCopyBufferToImage(b,&f,&w,&r,0);}dkCmdBufBarrier(b,DkBarrier_Full,~0u);}
  float*dy=(float*)(c+0x110000);for(int i=0;i<200*1024/4;i+=64)dy[i]=n*.001f; /* wisselende hoekpunten */
  dkCmdBufBindImageDescriptorSet(b,ga+0x200000,40);dkCmdBufBindSamplerDescriptorSet(b,ga+0x210000,1);
  DkRasterizerState rs;dkRasterizerStateDefaults(&rs);rs.cullMode=DkFace_None;DkColorState cs;dkColorStateDefaults(&cs);DkColorWriteState cw;dkColorWriteStateDefaults(&cw);DkDepthStencilState ds;dkDepthStencilStateDefaults(&ds);
  DkViewport vp={0,0,640,720,0,1};DkScissor sc={0,0,640,720};float id[176]={0};id[0]=id[5]=id[10]=id[15]=1;id[24]=1;id[25]=1;
  dkCmdBufPushConstants(b,ga+0x150000,0x200,0,0x200,id);
  DkImageView v0,v1,vd;dkImageViewDefaults(&v0,&gb[0]);dkImageViewDefaults(&v1,&gb[1]);dkImageViewDefaults(&vd,&dep);DkImageView const*cv[2]={&v0,&v1};
  dkCmdBufBindRenderTargets(b,cv,2,&vd);dkCmdBufSetViewports(b,0,&vp,1);dkCmdBufSetScissors(b,0,&sc,1);dkCmdBufClearColorFloat(b,0,15,0,0,0,1);dkCmdBufClearColorFloat(b,1,15,0,0,0,1);dkCmdBufClearDepthStencil(b,true,1,255,0);
  DkShader const*both[2]={&sh[0],&sh[1]};
  for(int i=0;i<N;i++){
   dkCmdBufBindShaders(b,DkStageFlag_GraphicsMask,both,2);
   dkCmdBufBindRasterizerState(b,&rs);dkCmdBufBindColorState(b,&cs);dkCmdBufBindColorWriteState(b,&cw);dkCmdBufBindDepthStencilState(b,&ds);
   id[0]=id[5]=.1f;id[12]=(i%25)/12.5f-1;id[13]=(i/25)/10.f-1;
   DkGpuAddr mu=ga+0x160000+(i&255)*0x200;dkCmdBufPushConstants(b,mu,0x200,0,0x100,id);
   for(int st=0;st<5;st+=4){dkCmdBufBindUniformBuffer(b,st,0,ga+0x150000,0x200);dkCmdBufBindUniformBuffer(b,st,1,mu,0x200);}
   dkCmdBufBindUniformBuffer(b,DkStage_Vertex,2,ga+0x1a0000,0xC000);
   DkResHandle h[6];for(int k=0;k<6;k++)h[k]=dkMakeTextureHandle((i/4*6+k)%40,0);dkCmdBufBindTextures(b,DkStage_Fragment,0,h,6);
   DkVtxAttribState at[4]={{0,0,0,DkVtxAttribSize_3x32,DkVtxAttribType_Float,0},{0,0,12,DkVtxAttribSize_3x32,DkVtxAttribType_Float,0},{0,0,24,DkVtxAttribSize_2x32,DkVtxAttribType_Float,0},{1,0,0,DkVtxAttribSize_4x8,DkVtxAttribType_Unorm,0}};
   DkVtxBufferState vb[2]={{sizeof(V),0},{4,0}};dkCmdBufBindVtxAttribState(b,at,4);dkCmdBufBindVtxBufferState(b,vb,2);
   dkCmdBufBindVtxBuffer(b,0,ga+(i%200)*0x1000,0x800);dkCmdBufBindVtxBuffer(b,1,ga+0x110000,200*1024);
   dkCmdBufBindIdxBuffer(b,DkIdxFormat_Uint16,ga+0x100000);dkCmdBufDrawIndexed(b,DkPrimitive_Triangles,294,1,0,0,0);
  }
  dkCmdBufBarrier(b,DkBarrier_Full,~0u);
  for(int i=0;i<12;i++){DkImageView w;dkImageViewDefaults(&w,&al2[i%6]);DkViewport p={0,0,AW[i%6],AH[i%6],0,1};DkScissor x={0,0,AW[i%6],AH[i%6]};dkCmdBufBindRenderTarget(b,&w,NULL);dkCmdBufSetViewports(b,0,&p,1);dkCmdBufSetScissors(b,0,&x,1);dkCmdBufDrawIndexed(b,DkPrimitive_Triangles,294,1,0,0,0);dkCmdBufBarrier(b,DkBarrier_Fragments,0);}
  DkImageView fv;dkImageViewDefaults(&fv,&fb[s]);DkImageRect r1={0,0,0,640,720,1},r2={0,0,0,1280,720,1};
  dkCmdBufBarrier(b,DkBarrier_Full,~0u);dkCmdBufBlitImage(b,&v0,&r1,&fv,&r2,0,1);
  dkQueueSubmitCommands(q,dkCmdBufFinishList(b));dkQueuePresentImage(q,ch,s);
 }
 return 0;}
