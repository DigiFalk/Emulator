/* Testprogramma voor de diensten die spellen bij het opstarten aanspreken, via de echte libnx. */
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

static void fonts(void) {
    say("pl %x\n", plInitialize(PlServiceType_User));
    PlFontData font;
    for (int i = 0; i < PlSharedFontType_Total; i++) {
        Result rc = plGetSharedFontByType(&font, i);
        say("lettertype %d: %x, %u bytes, %.4s\n", i, rc, font.size, (char *)font.address);
    }
    PlFontData all[PlSharedFontType_Total];
    s32 total = 0;
    Result rc = plGetSharedFont(0, all, PlSharedFontType_Total, &total);
    say("alle %x %d, zelfde plek %d\n", rc, total, all[5].address == font.address);
    plExit();
}

static void user(void) {
    say("acc %x\n", accountInitialize(AccountServiceType_Application));
    s32 count = 0, listed = 0;
    AccountUid list[ACC_USER_LIST_SIZE], first, again;
    Result rc = accountGetUserCount(&count);
    say("gebruikers %x %d\n", rc, count);
    rc = accountListAllUsers(list, ACC_USER_LIST_SIZE, &listed);
    say("lijst %x %d\n", rc, listed);
    rc = accountGetPreselectedUser(&first);
    say("gekozen %x, zelfde %d\n", rc, !memcmp(&first, &list[0], sizeof first));
    rc = accountGetPreselectedUser(&again);
    /* libnx onthoudt hem zelf; de dienst geeft hem maar één keer */
    say("nog eens %s\n", R_FAILED(rc) ? "niet" : "wel");
    AccountProfile profile;
    AccountProfileBase base;
    rc = accountGetProfile(&profile, first);
    say("profiel %x", rc);
    rc = accountProfileGet(&profile, NULL, &base);
    say(" %x %s\n", rc, base.nickname);
    accountProfileClose(&profile);
    accountExit();

    rc = fsdevMountSaveData("save", 0x0100ABCD00000000, first);
    say("voortgang %x\n", rc);
    if (R_SUCCEEDED(rc)) {
        FILE *f = fopen("save:/stand.bin", "wb");
        say("schrijven %d\n", f ? (int)fwrite("vijf!", 1, 5, f) : -1);
        if (f) fclose(f);
        say("vastleggen %x\n", fsdevCommitDevice("save"));
        fsdevUnmountDevice("save");
    }
}

static void rest(void) {
    u64 code = 0;
    SetLanguage language = 0;
    setInitialize();
    Result rc = setGetSystemLanguage(&code);
    say("taal %x %s", rc, (char *)&code);
    rc = setMakeLanguage(code, &language);
    say(" %x %d\n", rc, language);
    setExit();

    say("nifm %x\n", nifmInitialize(NifmServiceType_User));
    NifmInternetConnectionStatus status = 0;
    rc = nifmGetInternetConnectionStatus(NULL, NULL, &status);
    say("internet %s\n", R_FAILED(rc) ? "nee" : "ja");
    nifmExit();

    bool on = true;
    say("pctl %x", pctlInitialize());
    rc = pctlIsRestrictionEnabled(&on);
    say(" %x %d\n", rc, on);
    pctlExit();

    u8 random[32] = {0};
    int filled = 0;
    say("csrng %x", csrngInitialize());
    rc = csrngGetRandomBytes(random, sizeof random);
    for (int i = 0; i < 32; i++) filled |= random[i];
    say(" %x %d\n", rc, filled != 0);
    csrngExit();

    u32 charge = 0;
    say("psm %x", psmInitialize());
    rc = psmGetBatteryChargePercentage(&charge);
    say(" %x %u\n", rc, charge);
    psmExit();
}

int main(int argc, char **argv) {
    fonts();
    user();
    rest();
    return 0;
}
