/* Testprogramma voor de grafische chip: vlakken waarvan de hoekpuntshader alles uit een
   opslagbuffer leest, met een ASTC-textuur erop. Getekend met deko3d (zlib-licentie). */
#include <string.h>
#include <switch.h>
#include <deko3d.h>
#include "buffer.h"

#define W 1280
#define H 720

typedef struct { float place[4], middle[2]; uint32_t color, pad; } Row;
typedef struct { uint32_t count, skip[3]; Row rows[3]; } Rows;

static DkDevice dev;
static uint32_t align(uint32_t v, uint32_t a) { return (v + a - 1) & ~(a - 1); }
static DkMemBlock block(uint32_t size, uint32_t flags) {
    DkMemBlockMaker m; dkMemBlockMakerDefaults(&m, dev, align(size, 0x1000)); m.flags = flags; return dkMemBlockCreate(&m);
}

int main(void) {
    DkDeviceMaker dm; dkDeviceMakerDefaults(&dm); dev = dkDeviceCreate(&dm);
    uint32_t cached = DkMemBlockFlags_CpuUncached | DkMemBlockFlags_GpuCached;
    DkMemBlock code = block(0x10000, cached | DkMemBlockFlags_Code), data = block(0x10000, cached), cmdmem = block(0x10000, cached);
    DkImageLayoutMaker lm; DkImageLayout fl, tl;
    dkImageLayoutMakerDefaults(&lm, dev);
    lm.flags = DkImageFlags_UsageRender | DkImageFlags_UsagePresent | DkImageFlags_HwCompression;
    lm.format = DkImageFormat_RGBA8_Unorm; lm.dimensions[0] = W; lm.dimensions[1] = H;
    dkImageLayoutInitialize(&fl, &lm);
    lm.flags = 0; lm.format = DkImageFormat_RGBA_ASTC_4x4; lm.dimensions[0] = lm.dimensions[1] = 8;
    dkImageLayoutInitialize(&tl, &lm);
    uint32_t fsize = align(dkImageLayoutGetSize(&fl), dkImageLayoutGetAlignment(&fl));
    DkMemBlock fbs = block(2 * fsize, DkMemBlockFlags_GpuCached | DkMemBlockFlags_Image), texmem = block(dkImageLayoutGetSize(&tl), DkMemBlockFlags_GpuCached | DkMemBlockFlags_Image);
    DkImage fb[2], tex; DkImage const *list[2] = {&fb[0], &fb[1]};
    for (int i = 0; i < 2; i++) dkImageInitialize(&fb[i], &fl, fbs, i * fsize);
    dkImageInitialize(&tex, &tl, texmem, 0);
    DkSwapchainMaker sm; dkSwapchainMakerDefaults(&sm, dev, nwindowGetDefault(), list, 2);
    DkSwapchain chain = dkSwapchainCreate(&sm);
    DkQueueMaker qm; dkQueueMakerDefaults(&qm, dev); qm.flags = DkQueueFlags_Graphics;
    DkQueue queue = dkQueueCreate(&qm);

    DkShader sh[2]; char *at = dkMemBlockGetCpuAddr(code); DkShaderMaker m;
    memcpy(at, buffer_vert, sizeof buffer_vert); dkShaderMakerDefaults(&m, code, 0); dkShaderInitialize(&sh[0], &m);
    memcpy(at + 0x4000, buffer_frag, sizeof buffer_frag); dkShaderMakerDefaults(&m, code, 0x4000); dkShaderInitialize(&sh[1], &m);

    /* gegevens: opslagbuffer 0x120, descriptors 0x3000/0x3100, textuur 0x4000 */
    char *cpu = dkMemBlockGetCpuAddr(data); DkGpuAddr gpu = dkMemBlockGetGpuAddr(data);
    Rows *rows = (Rows *)(cpu + 0x120);
    *rows = (Rows){.count = 2, .rows = {
        {{0.1f, 0, 0.6f, 0.8f}, {-0.6f, 0}, 0xFFFFFFFF}, {{0, 0.1f, 0.6f, 0.8f}, {0.5f, -0.1f}, 0xFF0000FF}, {{0, 0, 2, 2}, {0, 0}, 0xFFFFFFFF}}};
    /* vier blokken van één kleur: linksboven geel, rechtsboven groen, linksonder blauw, rechtsonder wit */
    static const uint16_t colors[4][4] = {{0xFFFF, 0x8080, 0, 0xFFFF}, {0, 0xFFFF, 0, 0xFFFF}, {0x4040, 0, 0xFFFF, 0xFFFF}, {0xFFFF, 0xFFFF, 0xFFFF, 0xFFFF}};
    for (int i = 0; i < 4; i++) { uint64_t *b = (uint64_t *)(cpu + 0x4000 + i * 16); b[0] = 0xFFFFFFFFFFFFFDFC; memcpy(&b[1], colors[i], 8); }

    DkCmdBufMaker cm; dkCmdBufMakerDefaults(&cm, dev); DkCmdBuf c = dkCmdBufCreate(&cm);
    DkImageView texview; dkImageViewDefaults(&texview, &tex);
    DkImageDescriptor idesc; dkImageDescriptorInitialize(&idesc, &texview, false, false);
    DkSampler samp; dkSamplerDefaults(&samp); samp.minFilter = samp.magFilter = DkFilter_Nearest;
    DkSamplerDescriptor sdesc; dkSamplerDescriptorInitialize(&sdesc, &samp);
    DkCopyBuf from = {gpu + 0x4000, 0, 0}; DkImageRect rect = {0, 0, 0, 8, 8, 1};

    for (int n = 0; appletMainLoop(); n++) {
        int slot = dkQueueAcquireImage(queue, chain);
        dkQueueWaitIdle(queue);
        dkCmdBufClear(c); dkCmdBufAddMemory(c, cmdmem, 0, 0x10000);
        if (!n) {
            dkCmdBufCopyBufferToImage(c, &from, &texview, &rect, 0);
            dkCmdBufPushData(c, gpu + 0x3000, &idesc, sizeof idesc);
            dkCmdBufPushData(c, gpu + 0x3100, &sdesc, sizeof sdesc);
            dkCmdBufBarrier(c, DkBarrier_Full, DkInvalidateFlags_Image | DkInvalidateFlags_Descriptors | DkInvalidateFlags_L2Cache);
        }
        /* het tweede vlak wisselt van kleur: de buffer moet elke keer opnieuw gelezen worden */
        rows->rows[1].color = n & 1 ? 0xFF0000FF : 0xFFFFFFFF;
        dkCmdBufBindImageDescriptorSet(c, gpu + 0x3000, 1); dkCmdBufBindSamplerDescriptorSet(c, gpu + 0x3100, 1);
        DkImageView cv; dkImageViewDefaults(&cv, &fb[slot]);
        dkCmdBufBindRenderTarget(c, &cv, NULL);
        DkViewport vp = {0, 0, W, H, 0, 1}; DkScissor sc = {0, 0, W, H};
        dkCmdBufSetViewports(c, 0, &vp, 1); dkCmdBufSetScissors(c, 0, &sc, 1);
        dkCmdBufClearColorFloat(c, 0, DkColorMask_RGBA, 0, 0, 0, 1);
        DkRasterizerState rs; dkRasterizerStateDefaults(&rs); rs.cullMode = DkFace_None;
        DkColorState cs; dkColorStateDefaults(&cs); DkColorWriteState cw; dkColorWriteStateDefaults(&cw);
        DkDepthStencilState ds; dkDepthStencilStateDefaults(&ds); ds.depthTestEnable = ds.depthWriteEnable = false;
        DkShader const *both[2] = {&sh[0], &sh[1]};
        dkCmdBufBindShaders(c, DkStageFlag_GraphicsMask, both, 2);
        dkCmdBufBindStorageBuffer(c, DkStage_Vertex, 1, gpu + 0x120, sizeof(Rows));
        dkCmdBufBindTexture(c, DkStage_Fragment, 0, dkMakeTextureHandle(0, 0));
        dkCmdBufBindRasterizerState(c, &rs); dkCmdBufBindColorState(c, &cs); dkCmdBufBindColorWriteState(c, &cw); dkCmdBufBindDepthStencilState(c, &ds);
        dkCmdBufDraw(c, DkPrimitive_Triangles, 12, 1, 0, 0);
        dkQueueSubmitCommands(queue, dkCmdBufFinishList(c));
        dkQueuePresentImage(queue, chain, slot);
    }
    dkQueueWaitIdle(queue);
    return 0;
}
