/* Testprogramma voor onze kern: gebruikt libnx precies zoals echte homebrew dat doet.
   Schrijft uitkomsten als tekst, toont een vast patroon en reageert op knoppen. */
#include <stdarg.h>
#include <stdio.h>
#include <string.h>
#include <switch.h>
#include <unistd.h>

static void say(const char *fmt, ...) {
    char line[256];
    va_list va;
    va_start(va, fmt);
    int n = vsnprintf(line, sizeof line, fmt, va);
    va_end(va);
    svcOutputDebugString(line, n);
}

static Mutex lock;
static CondVar changed;
static int counter, turn;

static void count(void *arg) {
    for (int i = 0; i < 2000; i++) {
        mutexLock(&lock);
        int v = counter;
        if (i % 500 == 0) svcSleepThread(100000);
        counter = v + 1;
        mutexUnlock(&lock);
    }
}

static void ping(void *arg) {
    int me = (int)(intptr_t)arg;
    for (int i = 0; i < 200; i++) {
        mutexLock(&lock);
        while (turn != me) condvarWait(&changed, &lock);
        turn = !me;
        condvarWakeAll(&changed);
        mutexUnlock(&lock);
    }
}

static void threads(void) {
    Thread t[4];
    for (int i = 0; i < 4; i++) {
        Result rc = threadCreate(&t[i], count, NULL, NULL, 0x4000, 0x2C, i % 3);
        if (R_FAILED(rc)) say("threadCreate %x\n", rc);
        threadStart(&t[i]);
    }
    for (int i = 0; i < 4; i++) { threadWaitForExit(&t[i]); threadClose(&t[i]); }
    say("teller %d\n", counter);

    for (int i = 0; i < 2; i++) {
        threadCreate(&t[i], ping, (void *)(intptr_t)i, NULL, 0x4000, 0x2C, i);
        threadStart(&t[i]);
    }
    for (int i = 0; i < 2; i++) { threadWaitForExit(&t[i]); threadClose(&t[i]); }
    say("om de beurt klaar, beurt %d\n", turn);

    mutexLock(&lock);
    Result rc = condvarWaitTimeout(&changed, &lock, 2000000);
    mutexUnlock(&lock);
    say("wachttijd voorbij %x\n", rc);

    UTimer timer;
    int index;
    utimerCreate(&timer, 3000000, TimerType_OneShot);
    utimerStart(&timer);
    rc = waitMulti(&index, UINT64_MAX, waiterForUTimer(&timer));
    say("wekker %x %d\n", rc, index);
}

static void files(void) {
    char text[64] = "";
    mkdir("sdmc:/map", 0777);
    FILE *f = fopen("sdmc:/map/test.txt", "w");
    fprintf(f, "hallo %d", 42);
    fclose(f);
    f = fopen("sdmc:/MAP/Test.txt", "r");
    fgets(text, sizeof text, f);
    fclose(f);
    say("bestand '%s'\n", text);
    say("bestaat niet %d\n", fopen("sdmc:/niets", "r") == NULL);

    FsFileSystem *sd = fsdevGetDeviceFileSystem("sdmc");
    FsDir dir;
    FsDirectoryEntry entry;
    s64 n = 0;
    fsFsOpenDirectory(sd, "/", FsDirOpenMode_ReadDirs | FsDirOpenMode_ReadFiles, &dir);
    while (R_SUCCEEDED(fsDirRead(&dir, &n, 1, &entry)) && n) say("map bevat %s %d\n", entry.name, entry.type);
    fsDirClose(&dir);
    remove("sdmc:/map/test.txt");
    say("weg %d\n", rmdir("sdmc:/map"));
}

int main(void) {
    threads();
    files();
    u64 now = 0;
    say("klok %x %d\n", timeGetCurrentTime(TimeType_Default, &now), now > 1700000000);

    TimeCalendarTime date = {2024, 12, 31, 23, 59, 59, 0};
    u64 when = 0;
    s32 found = 0;
    timeToPosixTimeWithMyRule(&date, &when, 1, &found);
    say("datum %lu %d\n", when, found);

    Framebuffer fb;
    framebufferCreate(&fb, nwindowGetDefault(), 1280, 720, PIXEL_FORMAT_RGBA_8888, 2);
    framebufferMakeLinear(&fb);
    padConfigureInput(1, HidNpadStyleSet_NpadStandard);
    hidInitializeTouchScreen();
    PadState pad;
    padInitializeDefault(&pad);
    say("speelt\n");
    while (appletMainLoop()) {
        padUpdate(&pad);
        u64 down = padGetButtonsDown(&pad);
        if (down) {
            HidAnalogStickState l = padGetStickPos(&pad, 0);
            HidTouchScreenState touch = {0};
            hidGetTouchScreenStates(&touch, 1);
            say("knoppen %lx stick %d %d", down, l.x, l.y);
            if (touch.count) say(" aanraking %d %d", touch.touches[0].x, touch.touches[0].y);
            say("\n");
        }
        if (down & HidNpadButton_Plus) break;
        u32 stride;
        u32 *px = framebufferBegin(&fb, &stride);
        for (int y = 0; y < 720; y++)
            for (int x = 0; x < 1280; x++) px[y * stride / 4 + x] = RGBA8_MAXALPHA(x, y, (x >> 8) << 4 | y >> 8);
        framebufferEnd(&fb);
    }
    framebufferClose(&fb);
    say("tot ziens\n");
    return 0;
}
