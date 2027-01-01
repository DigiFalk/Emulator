/* Testprogramma voor het geluid: speelt via de echte libnx eerst los geluid en dan een stem door
   de mengtafel. Bij beide klinkt links een hoge en rechts een lage blokgolf. */
#include <malloc.h>
#include <stdarg.h>
#include <stdio.h>
#include <string.h>
#include <switch.h>

static void say(const char *fmt, ...) {
    char line[256];
    va_list va;
    va_start(va, fmt);
    int n = vsnprintf(line, sizeof line, fmt, va);
    va_end(va);
    svcOutputDebugString(line, n);
}

#define SAMPLES 4800
static s16 wave[0x8000] __attribute__((aligned(0x1000)));
static u8 pool[0x10000] __attribute__((aligned(0x1000)));

static void fill(s16 *to, int loud) {
    for (int i = 0; i < SAMPLES; i++) {
        to[i * 2] = i / 24 & 1 ? loud : -loud;
        to[i * 2 + 1] = i / 240 & 1 ? loud : -loud;
    }
}

static void direct(void) {
    Result open = audoutInitialize(), start = audoutStartAudioOut();
    say("audout %x %x\n", open, start);
    say("%u Hz, %u kanalen, soort %u\n", audoutGetSampleRate(), audoutGetChannelCount(), audoutGetPcmFormat());
    fill(wave, 8000);
    AudioOutBuffer buffer = {0}, *done = 0;
    buffer.buffer = wave;
    buffer.buffer_size = sizeof wave;
    buffer.data_size = SAMPLES * 4;
    Result rc = audoutPlayBuffer(&buffer, &done);
    say("gespeeld %x %d\n", rc, done == &buffer);
    audoutStopAudioOut();
    audoutExit();
}

static void mixer(void) {
    static const AudioRendererConfig config = {
        .output_rate = AudioRendererOutputRate_48kHz, .num_voices = 24, .num_effects = 0, .num_sinks = 1, .num_mix_objs = 1, .num_mix_buffers = 2,
    };
    say("audren %x\n", audrenInitialize(&config));
    AudioDriver driver;
    say("driver %x\n", audrvCreate(&driver, &config, 2));
    fill((s16 *)pool, 16000);
    armDCacheFlush(pool, sizeof pool);
    int id = audrvMemPoolAdd(&driver, pool, sizeof pool);
    audrvMemPoolAttach(&driver, id);
    static const u8 channels[] = {0, 1};
    say("uitgang %d\n", audrvDeviceSinkAdd(&driver, AUDREN_DEFAULT_DEVICE_NAME, 2, channels));
    Result update = audrvUpdate(&driver), start = audrenStartAudioRenderer();
    say("update %x, start %x\n", update, start);

    audrvVoiceInit(&driver, 0, 2, PcmFormat_Int16, 48000);
    audrvVoiceSetDestinationMix(&driver, 0, AUDREN_FINAL_MIX_ID);
    for (int from = 0; from < 2; from++)
        for (int to = 0; to < 2; to++) audrvVoiceSetMixFactor(&driver, 0, from == to ? 0.5f : 0, from, to);
    AudioDriverWaveBuf piece = {0};
    piece.data_raw = pool;
    piece.size = SAMPLES * 4;
    piece.end_sample_offset = SAMPLES;
    audrvVoiceAddWaveBuf(&driver, 0, &piece);
    audrvVoiceStart(&driver, 0);
    u32 most = 0, rounds = 0;
    for (; piece.state != AudioDriverWaveBufState_Done && rounds < 200; rounds++) {
        Result rc = audrvUpdate(&driver);
        if (R_FAILED(rc)) { say("update mislukt %x\n", rc); break; }
        u32 now = audrvVoiceGetPlayedSampleCount(&driver, 0);
        if (now > most) most = now;
        audrenWaitFrame();
    }
    say("stem klaar %d, op tijd %d, gespeeld %u\n", piece.state == AudioDriverWaveBufState_Done, rounds >= 15 && rounds <= 60, most);
    audrvClose(&driver);
    audrenExit();
}

int main(int argc, char **argv) {
    direct();
    mixer();
    return 0;
}
