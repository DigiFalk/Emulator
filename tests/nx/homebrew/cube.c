/* Testprogramma voor de grafische chip: een kubus met textuur, licht, dieptebuffer en een
   doorschijnende driehoek ervoor. Getekend met deko3d (zlib-licentie). */
#include <math.h>
#include <string.h>
#include <switch.h>
#include <deko3d.h>
#include "shaders.h"

#define W 1280
#define H 720
#define CODE 0x10000
#define CMD 0x10000
#define DATA 0x80000

typedef struct { float pos[3], normal[3], uv[2]; } Vertex;
typedef struct { float mvp[16], turn[16], light[4]; } Uniforms;

static DkDevice dev;
static DkMemBlock code, data, fbs, depthmem, texmem, cmdmem[2];
static uint32_t code_at;
static DkShader sh[4];

static uint32_t align(uint32_t v, uint32_t a) { return (v + a - 1) & ~(a - 1); }
static DkMemBlock block(uint32_t size, uint32_t flags) {
    DkMemBlockMaker m; dkMemBlockMakerDefaults(&m, dev, align(size, 0x1000)); m.flags = flags; return dkMemBlockCreate(&m);
}
static void shader(DkShader *s, const void *p, uint32_t n) {
    memcpy((char *)dkMemBlockGetCpuAddr(code) + code_at, p, n);
    DkShaderMaker m; dkShaderMakerDefaults(&m, code, code_at); dkShaderInitialize(s, &m);
    code_at = align(code_at + n, DK_SHADER_CODE_ALIGNMENT);
}
static void mul(float *o, const float *a, const float *b) { /* kolommen */
    for (int c = 0; c < 4; c++) for (int r = 0; r < 4; r++) { float s = 0; for (int k = 0; k < 4; k++) s += a[k * 4 + r] * b[c * 4 + k]; o[c * 4 + r] = s; }
}

int main(void) {
    DkDeviceMaker dm; dkDeviceMakerDefaults(&dm); dev = dkDeviceCreate(&dm);
    uint32_t cached = DkMemBlockFlags_CpuUncached | DkMemBlockFlags_GpuCached;
    code = block(CODE, cached | DkMemBlockFlags_Code);
    data = block(DATA, cached);
    DkImageLayoutMaker lm; DkImageLayout fl, dl, tl;
    dkImageLayoutMakerDefaults(&lm, dev);
    lm.flags = DkImageFlags_UsageRender | DkImageFlags_UsagePresent | DkImageFlags_HwCompression;
    lm.format = DkImageFormat_RGBA8_Unorm; lm.dimensions[0] = W; lm.dimensions[1] = H;
    dkImageLayoutInitialize(&fl, &lm);
    lm.flags = DkImageFlags_UsageRender | DkImageFlags_HwCompression; lm.format = DkImageFormat_Z24S8;
    dkImageLayoutInitialize(&dl, &lm);
    lm.flags = 0; lm.format = DkImageFormat_RGBA8_Unorm; lm.dimensions[0] = lm.dimensions[1] = 64;
    dkImageLayoutInitialize(&tl, &lm);
    uint32_t fsize = align(dkImageLayoutGetSize(&fl), dkImageLayoutGetAlignment(&fl));
    fbs = block(2 * fsize, DkMemBlockFlags_GpuCached | DkMemBlockFlags_Image);
    depthmem = block(dkImageLayoutGetSize(&dl), DkMemBlockFlags_GpuCached | DkMemBlockFlags_Image);
    texmem = block(dkImageLayoutGetSize(&tl), DkMemBlockFlags_GpuCached | DkMemBlockFlags_Image);
    DkImage fb[2], depth, tex; DkImage const *list[2] = {&fb[0], &fb[1]};
    for (int i = 0; i < 2; i++) dkImageInitialize(&fb[i], &fl, fbs, i * fsize);
    dkImageInitialize(&depth, &dl, depthmem, 0);
    dkImageInitialize(&tex, &tl, texmem, 0);
    DkSwapchainMaker sm; dkSwapchainMakerDefaults(&sm, dev, nwindowGetDefault(), list, 2);
    DkSwapchain chain = dkSwapchainCreate(&sm);
    DkQueueMaker qm; dkQueueMakerDefaults(&qm, dev); qm.flags = DkQueueFlags_Graphics;
    DkQueue queue = dkQueueCreate(&qm);

    shader(&sh[0], cube_vert, sizeof cube_vert); shader(&sh[1], cube_frag, sizeof cube_frag);
    shader(&sh[2], flat_vert, sizeof flat_vert); shader(&sh[3], flat_frag, sizeof flat_frag);

    /* gegevens: hoekpunten 0, indexen 0x1000, uniform 0x2000, descriptors 0x3000/0x3100, textuur 0x10000 */
    char *cpu = dkMemBlockGetCpuAddr(data); DkGpuAddr gpu = dkMemBlockGetGpuAddr(data);
    Vertex *v = (Vertex *)cpu; uint16_t *ix = (uint16_t *)(cpu + 0x1000);
    for (int f = 0; f < 6; f++) for (int c = 0; c < 4; c++) {
        int axis = f / 2; float side = f & 1 ? 1 : -1, a = c & 1 ? 1 : -1, b = c & 2 ? 1 : -1;
        Vertex *p = &v[f * 4 + c]; memset(p, 0, sizeof *p);
        p->pos[axis] = side; p->pos[(axis + 1) % 3] = a * side; p->pos[(axis + 2) % 3] = b;
        p->normal[axis] = side; p->uv[0] = (a + 1) / 2; p->uv[1] = (b + 1) / 2;
        static const int q[6] = {0, 1, 2, 2, 1, 3};
        if (!c) for (int i = 0; i < 6; i++) ix[f * 6 + i] = f * 4 + q[i];
    }
    uint32_t *t = (uint32_t *)(cpu + 0x10000);
    for (int y = 0; y < 64; y++) for (int x = 0; x < 64; x++)
        t[y * 64 + x] = (x < 4 || y < 4) ? 0xFF2040FF : ((x >> 3) + (y >> 3)) & 1 ? 0xFF40C0FF : 0xFF000000 | x * 4 << 16 | y * 4 << 8 | 0x30;

    DkCmdBufMaker cm; dkCmdBufMakerDefaults(&cm, dev); DkCmdBuf cmd[2];
    for (int i = 0; i < 2; i++) { cmdmem[i] = block(CMD, cached); cmd[i] = dkCmdBufCreate(&cm); }
    DkImageView texview; dkImageViewDefaults(&texview, &tex);
    DkImageDescriptor idesc; dkImageDescriptorInitialize(&idesc, &texview, false, false);
    DkSampler samp; dkSamplerDefaults(&samp); samp.minFilter = samp.magFilter = DkFilter_Nearest;
    DkSamplerDescriptor sdesc; dkSamplerDescriptorInitialize(&sdesc, &samp);
    DkCopyBuf from = {gpu + 0x10000, 0, 0}; DkImageRect rect = {0, 0, 0, 64, 64, 1};

    for (int n = 0; appletMainLoop(); n++) {
        int slot = dkQueueAcquireImage(queue, chain);
        DkCmdBuf c = cmd[n & 1];
        dkCmdBufClear(c); dkCmdBufAddMemory(c, cmdmem[n & 1], 0, CMD);
        if (!n) {
            dkCmdBufCopyBufferToImage(c, &from, &texview, &rect, 0);
            dkCmdBufPushData(c, gpu + 0x3000, &idesc, sizeof idesc);
            dkCmdBufPushData(c, gpu + 0x3100, &sdesc, sizeof sdesc);
            dkCmdBufBarrier(c, DkBarrier_Full, DkInvalidateFlags_Image | DkInvalidateFlags_Descriptors | DkInvalidateFlags_L2Cache);
        }
        dkCmdBufBindImageDescriptorSet(c, gpu + 0x3000, 1);
        dkCmdBufBindSamplerDescriptorSet(c, gpu + 0x3100, 1);
        DkImageView cv, dv; dkImageViewDefaults(&cv, &fb[slot]); dkImageViewDefaults(&dv, &depth);
        dkCmdBufBindRenderTarget(c, &cv, &dv);
        DkViewport vp = {0, 0, W, H, 0, 1}; DkScissor sc = {0, 0, W, H};
        dkCmdBufSetViewports(c, 0, &vp, 1); dkCmdBufSetScissors(c, 0, &sc, 1);
        dkCmdBufClearColorFloat(c, 0, DkColorMask_RGBA, 0.1f, 0.12f, 0.2f, 1);
        dkCmdBufClearDepthStencil(c, true, 1.0f, 0xFF, 0);

        float a = 0.6f + n * 0.03f, s = sinf(a), o = cosf(a), s2 = 0.5f, o2 = 0.8660254f;
        float ry[16] = {o, 0, -s, 0, 0, 1, 0, 0, s, 0, o, 0, 0, 0, 0, 1}, rx[16] = {1, 0, 0, 0, 0, o2, s2, 0, 0, -s2, o2, 0, 0, 0, 0, 1};
        float move[16] = {1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, 0, 0, -5, 1}, near = 0.1f, far = 20, k = 1.8f;
        float proj[16] = {k * H / W, 0, 0, 0, 0, k, 0, 0, 0, 0, far / (near - far), -1, 0, 0, near * far / (near - far), 0};
        Uniforms u = {.light = {0.4f, 0.7f, 0.6f, 0.25f}}; float mv[16];
        mul(u.turn, rx, ry); mul(mv, move, u.turn); mul(u.mvp, proj, mv);
        dkCmdBufPushConstants(c, gpu + 0x2000, 0x200, 0, sizeof u, &u);

        DkRasterizerState rs; dkRasterizerStateDefaults(&rs); rs.cullMode = DkFace_Back;
        DkColorState cs; dkColorStateDefaults(&cs); DkColorWriteState cw; dkColorWriteStateDefaults(&cw);
        DkDepthStencilState ds; dkDepthStencilStateDefaults(&ds);
        DkShader const *first[2] = {&sh[0], &sh[1]}, *second[2] = {&sh[2], &sh[3]};
        dkCmdBufBindShaders(c, DkStageFlag_GraphicsMask, first, 2);
        dkCmdBufBindUniformBuffer(c, DkStage_Vertex, 0, gpu + 0x2000, 0x200);
        dkCmdBufBindUniformBuffer(c, DkStage_Fragment, 0, gpu + 0x2000, 0x200);
        dkCmdBufBindTexture(c, DkStage_Fragment, 0, dkMakeTextureHandle(0, 0));
        dkCmdBufBindRasterizerState(c, &rs); dkCmdBufBindColorState(c, &cs); dkCmdBufBindColorWriteState(c, &cw); dkCmdBufBindDepthStencilState(c, &ds);
        DkVtxAttribState at[3] = {{0, 0, 0, DkVtxAttribSize_3x32, DkVtxAttribType_Float, 0}, {0, 0, 12, DkVtxAttribSize_3x32, DkVtxAttribType_Float, 0}, {0, 0, 24, DkVtxAttribSize_2x32, DkVtxAttribType_Float, 0}};
        DkVtxBufferState vb = {sizeof(Vertex), 0};
        dkCmdBufBindVtxAttribState(c, at, 3); dkCmdBufBindVtxBufferState(c, &vb, 1);
        dkCmdBufBindVtxBuffer(c, 0, gpu, 0x1000); dkCmdBufBindIdxBuffer(c, DkIdxFormat_Uint16, gpu + 0x1000);
        dkCmdBufDrawIndexed(c, DkPrimitive_Triangles, 36, 1, 0, 0, 0);

        rs.cullMode = DkFace_None; dkColorStateSetBlendEnable(&cs, 0, true); ds.depthTestEnable = false; ds.depthWriteEnable = false;
        DkBlendState bs; dkBlendStateDefaults(&bs);
        dkCmdBufBindShaders(c, DkStageFlag_GraphicsMask, second, 2);
        dkCmdBufBindRasterizerState(c, &rs); dkCmdBufBindColorState(c, &cs); dkCmdBufBindBlendStates(c, 0, &bs, 1); dkCmdBufBindDepthStencilState(c, &ds);
        dkCmdBufDraw(c, DkPrimitive_Triangles, 3, 1, 0, 0);
        dkQueueSubmitCommands(queue, dkCmdBufFinishList(c));
        dkQueuePresentImage(queue, chain, slot);
    }
    dkQueueWaitIdle(queue);
    return 0;
}
