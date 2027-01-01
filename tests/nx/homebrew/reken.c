/* Testprogramma voor de grafische chip: een rekenprogramma met gedeeld geheugen, tellers, een
   opslagbuffer en beelden om in te schrijven, en wissen in een 3D-beeld. Met deko3d (zlib-licentie). */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <switch.h>
#include <deko3d.h>
#include "reken.h"

#define W 64
#define H 32

static DkDevice dev;
static uint32_t align(uint32_t v, uint32_t a) { return (v + a - 1) & ~(a - 1); }
static DkMemBlock block(uint32_t size, uint32_t flags) {
    DkMemBlockMaker m; dkMemBlockMakerDefaults(&m, dev, align(size, 0x1000)); m.flags = flags; return dkMemBlockCreate(&m);
}
static int near(float a, float b, float by) { return a - b <= by && b - a <= by; }

int main(void) {
    DkDeviceMaker dm; dkDeviceMakerDefaults(&dm); dev = dkDeviceCreate(&dm);
    uint32_t cached = DkMemBlockFlags_CpuUncached | DkMemBlockFlags_GpuCached;
    DkMemBlock code = block(0x10000, cached | DkMemBlockFlags_Code), data = block(0x20000, cached), cmdmem = block(0x10000, cached);
    DkImageLayoutMaker lm; DkImageLayout il[4];
    DkImageFormat const formats[4] = {DkImageFormat_RGBA8_Unorm, DkImageFormat_RGBA8_Unorm, DkImageFormat_R32_Float, DkImageFormat_RGBA8_Unorm};
    DkImage image[4]; DkMemBlock mem[4];
    for (int i = 0; i < 4; i++) {
        dkImageLayoutMakerDefaults(&lm, dev);
        lm.flags = i == 3 ? DkImageFlags_UsageRender : i ? DkImageFlags_UsageLoadStore : 0;
        lm.format = formats[i]; lm.dimensions[0] = W; lm.dimensions[1] = H;
        if (i == 3) { lm.type = DkImageType_3D; lm.dimensions[2] = 4; }
        dkImageLayoutInitialize(&il[i], &lm);
        mem[i] = block(dkImageLayoutGetSize(&il[i]), DkMemBlockFlags_GpuCached | DkMemBlockFlags_Image);
        dkImageInitialize(&image[i], &il[i], mem[i], 0);
    }
    DkQueueMaker qm; dkQueueMakerDefaults(&qm, dev); qm.flags = DkQueueFlags_Graphics | DkQueueFlags_Compute;
    DkQueue queue = dkQueueCreate(&qm);
    DkShader shader; DkShaderMaker m;
    memcpy(dkMemBlockGetCpuAddr(code), reken_comp, sizeof reken_comp);
    dkShaderMakerDefaults(&m, code, 0); dkShaderInitialize(&shader, &m);

    /* gegevens: buffer 0, constanten 0x1000, descriptors 0x2000/0x2100, textuur 0x4000, uitkomsten 0x8000/0xC000/0x10000 */
    char *cpu = dkMemBlockGetCpuAddr(data); DkGpuAddr gpu = dkMemBlockGetGpuAddr(data);
    uint32_t *sum = (uint32_t *)cpu, *pixels = (uint32_t *)(cpu + 0x4000);
    struct { float k[4]; uint32_t m[4]; } *set = (void *)(cpu + 0x1000);
    set->k[0] = 0.5f; set->k[1] = 1; set->m[0] = 3;
    for (int i = 0; i < W * H; i++) pixels[i] = (i % W * 2) | (i / W * 4) << 8 | 0xFF000000;
    DkSampler samp; dkSamplerDefaults(&samp); DkSamplerDescriptor sd; dkSamplerDescriptorInitialize(&sd, &samp); memcpy(cpu + 0x2100, &sd, sizeof sd);
    DkImageView view[4];
    for (int i = 0; i < 4; i++) {
        dkImageViewDefaults(&view[i], &image[i]);
        DkImageDescriptor d; dkImageDescriptorInitialize(&d, &view[i], i == 1 || i == 2, false);
        memcpy(cpu + 0x2000 + i * sizeof d, &d, sizeof d);
    }
    DkCmdBufMaker cm; dkCmdBufMakerDefaults(&cm, dev); DkCmdBuf c = dkCmdBufCreate(&cm);
    dkCmdBufAddMemory(c, cmdmem, 0, 0x10000);
    DkCopyBuf from = {gpu + 0x4000, 0, 0}; DkImageRect rect = {0, 0, 0, W, H, 1};
    dkCmdBufCopyBufferToImage(c, &from, &view[0], &rect, 0);
    dkCmdBufBindImageDescriptorSet(c, gpu + 0x2000, 4); dkCmdBufBindSamplerDescriptorSet(c, gpu + 0x2100, 1);
    dkCmdBufBarrier(c, DkBarrier_Full, DkInvalidateFlags_Image | DkInvalidateFlags_Descriptors);
    DkShader const *one[1] = {&shader}; dkCmdBufBindShaders(c, DkStageFlag_Compute, one, 1);
    dkCmdBufBindUniformBuffer(c, DkStage_Compute, 0, gpu + 0x1000, 0x100);
    dkCmdBufBindStorageBuffer(c, DkStage_Compute, 0, gpu, 0x200);
    dkCmdBufBindTexture(c, DkStage_Compute, 0, dkMakeTextureHandle(0, 0));
    dkCmdBufBindImage(c, DkStage_Compute, 0, dkMakeImageHandle(1)); dkCmdBufBindImage(c, DkStage_Compute, 1, dkMakeImageHandle(2));
    dkCmdBufDispatchCompute(c, W / 8, H / 4, 1);
    dkCmdBufDispatchCompute(c, W / 8, H / 4, 1);
    dkCmdBufBarrier(c, DkBarrier_Full, DkInvalidateFlags_Image);
    DkImageView const *target[1] = {&view[3]}; DkScissor cut = {0, 0, W, H};
    dkCmdBufBindRenderTargets(c, target, 1, NULL); dkCmdBufSetScissors(c, 0, &cut, 1);
    dkCmdBufClearColorFloat(c, 0, DkColorMask_RGBA, 1.0f, 0.2f, 0.0f, 1.0f);
    dkCmdBufBarrier(c, DkBarrier_Full, DkInvalidateFlags_Image);
    for (int i = 1; i < 4; i++) { DkCopyBuf to = {gpu + 0x4000 + i * 0x4000, 0, 0}; dkCmdBufCopyImageToBuffer(c, &view[i], &rect, &to, 0); }
    dkQueueSubmitCommands(queue, dkCmdBufFinishList(c)); dkQueueWaitIdle(queue);

    int wrong[4] = {0};
    uint32_t *out = (uint32_t *)(cpu + 0x8000), *solid = (uint32_t *)(cpu + 0x10000); float *other = (float *)(cpu + 0xC000);
    float extra = (31.5f * 2 + 1) * 0.5f, green = 15.5f * 4;
    for (int y = 0; y < H; y++) for (int x = 0; x < W; x++) {
        uint32_t v = out[y * W + x]; int lx = 7 - x % 8, ly = 3 - y % 4;
        wrong[0] += !near(v & 255, x * 2 + extra, 2) || !near(v >> 8 & 255, y * 4 + green, 2);
        wrong[1] += !near(other[y * W + x], (x / 8 * 8 + lx) * 2 + extra + 3, 3);
        wrong[2] += solid[y * W + x] != 0xFF0033FF;
    }
    for (int i = 0; i < 64; i++) wrong[3] += !near(sum[i], 32 * (i / 8 * 16 + 7 + extra + 3), 70);
    char text[100];
    int len = snprintf(text, sizeof text, "fout %d %d %d %d, totaal %lu\n", wrong[0], wrong[1], wrong[2], wrong[3], (unsigned long)sum[64]);
    svcOutputDebugString(text, len);
    return 0;
}
