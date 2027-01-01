/* Testprogramma voor de grafische chip: beelden van verschillende maten die hetzelfde geheugen
   hergebruiken, zoals grote spellen met hun tussenbeelden doen. Met deko3d (zlib-licentie). */
#include <stdio.h>
#include <string.h>
#include <switch.h>
#include <deko3d.h>

static DkDevice dev;
static uint32_t align(uint32_t v, uint32_t a) { return (v + a - 1) & ~(a - 1); }
static DkMemBlock block(uint32_t size, uint32_t flags) {
    DkMemBlockMaker m; dkMemBlockMakerDefaults(&m, dev, align(size, 0x1000)); m.flags = flags; return dkMemBlockCreate(&m);
}
static DkImage picture(DkMemBlock mem, uint32_t at, DkImageFormat format, uint32_t w, uint32_t h) {
    DkImageLayoutMaker lm; DkImageLayout l; DkImage image;
    dkImageLayoutMakerDefaults(&lm, dev); lm.flags = DkImageFlags_UsageRender; lm.format = format; lm.dimensions[0] = w; lm.dimensions[1] = h;
    dkImageLayoutInitialize(&l, &lm); dkImageInitialize(&image, &l, mem, at); return image;
}
static void clear(DkCmdBuf c, DkImage *image, uint32_t w, uint32_t h, float r, float g) {
    DkImageView v; dkImageViewDefaults(&v, image); DkImageView const *t[1] = {&v}; DkScissor cut = {0, 0, w, h};
    dkCmdBufBarrier(c, DkBarrier_Full, DkInvalidateFlags_Image);
    dkCmdBufBindRenderTargets(c, t, 1, NULL); dkCmdBufSetScissors(c, 0, &cut, 1); dkCmdBufClearColorFloat(c, 0, DkColorMask_RGBA, r, g, 0.0f, 1.0f);
}
static void fetch(DkCmdBuf c, DkImage *image, uint32_t w, uint32_t h, DkGpuAddr to) {
    DkImageView v; dkImageViewDefaults(&v, image); DkCopyBuf b = {to, 0, 0}; DkImageRect r = {0, 0, 0, w, h, 1};
    dkCmdBufBarrier(c, DkBarrier_Full, DkInvalidateFlags_Image); dkCmdBufCopyImageToBuffer(c, &v, &r, &b, 0);
}

int main(void) {
    DkDeviceMaker dm; dkDeviceMakerDefaults(&dm); dev = dkDeviceCreate(&dm);
    DkMemBlock mem = block(0x80000, DkMemBlockFlags_GpuCached | DkMemBlockFlags_Image);
    DkMemBlock data = block(0x80000, DkMemBlockFlags_CpuUncached | DkMemBlockFlags_GpuCached), cmdmem = block(0x10000, DkMemBlockFlags_CpuUncached | DkMemBlockFlags_GpuCached);
    DkQueueMaker qm; dkQueueMakerDefaults(&qm, dev); qm.flags = DkQueueFlags_Graphics; DkQueue queue = dkQueueCreate(&qm);
    DkCmdBufMaker cm; dkCmdBufMakerDefaults(&cm, dev); DkCmdBuf c = dkCmdBufCreate(&cm); dkCmdBufAddMemory(c, cmdmem, 0, 0x10000);
    DkGpuAddr gpu = dkMemBlockGetGpuAddr(data);

    /* Groot en in een andere indeling, daarna een klein beeld op dezelfde plek. */
    DkImage big = picture(mem, 0, DkImageFormat_RGBA16_Float, 256, 128), small = picture(mem, 0, DkImageFormat_RGBA8_Unorm, 128, 64), same = picture(mem, 0, DkImageFormat_RGBA8_Unorm, 128, 56);
    clear(c, &same, 128, 56, 0, 0);
    clear(c, &big, 256, 128, 1, 0);
    clear(c, &small, 128, 64, 0, 1);
    /* De helft links wordt rood; rechts moet groen blijven. */
    clear(c, &same, 64, 56, 1, 0);
    fetch(c, &same, 128, 56, gpu);

    /* Een ouder groot beeld opvragen mag het nieuwere kleine beeld niet wegdrukken, en andersom. */
    clear(c, &big, 256, 128, 1, 0);
    clear(c, &small, 128, 64, 0, 1);
    DkImage rest = picture(mem, 0x10000, DkImageFormat_RGBA8_Unorm, 128, 64);
    fetch(c, &rest, 128, 64, gpu + 0x10000);
    clear(c, &small, 64, 64, 1, 0);
    fetch(c, &small, 128, 64, gpu + 0x20000);
    dkQueueSubmitCommands(queue, dkCmdBufFinishList(c)); dkQueueWaitIdle(queue);

    uint32_t *out = dkMemBlockGetCpuAddr(data); int wrong[3] = {0};
    for (int i = 0; i < 128 * 56; i++) wrong[0] += out[i] != (i % 128 < 64 ? 0xFF0000FF : 0xFF00FF00);
    /* Rood in halve kommagetallen: 1, 0, 0, 1. */
    for (int i = 0; i < 128 * 64; i++) wrong[1] += out[0x4000 + i] != (i & 1 ? 0x3C000000 : 0x00003C00);
    for (int i = 0; i < 128 * 64; i++) wrong[2] += out[0x8000 + i] != (i % 128 < 64 ? 0xFF0000FF : 0xFF00FF00);
    char text[100];
    svcOutputDebugString(text, snprintf(text, sizeof text, "fout %d %d %d\n", wrong[0], wrong[1], wrong[2]));
    return 0;
}
