/* Testprogramma voor internet en amiibo, via de echte libnx: alles start, maar niets is bereikbaar. */
#include <stdarg.h>
#include <stdio.h>
#include <string.h>
#include <errno.h>
#include <sys/socket.h>
#include <netinet/in.h>
#include <netdb.h>
#include <switch.h>

extern __thread int g_bsdErrno;

static void say(const char *fmt, ...) {
    char line[256];
    va_list va;
    va_start(va, fmt);
    int n = vsnprintf(line, sizeof line, fmt, va);
    va_end(va);
    svcOutputDebugString(line, n);
}

int main(void) {
    say("bsd %x\n", bsdInitialize(bsdGetDefaultInitConfig(), 1, BsdServiceType_User));
    int s = bsdSocket(AF_INET, SOCK_STREAM, 0);
    struct sockaddr_in to = {.sin_family = AF_INET, .sin_port = 0x5000, .sin_addr.s_addr = 0x0100007F};
    int r = bsdConnect(s, (struct sockaddr *)&to, sizeof to);
    say("socket %d, verbinden %d %d\n", s >= 0, r, g_bsdErrno);
    char data[4];
    r = (int)bsdRecv(s, data, 4, 0);
    say("lezen %d %d, sluiten %d\n", r, g_bsdErrno, bsdClose(s));
    bsdExit();

    say("ssl %x\n", sslInitialize(1));
    SslContext context;
    SslConnection connection;
    Result a = sslCreateContext(&context, SslVersion_Auto), b = sslContextCreateConnection(&context, &connection);
    u32 size, certs;
    say("ssl-verbinding %x %x, handdruk lukt %d\n", a, b, R_SUCCEEDED(sslConnectionDoHandshake(&connection, &size, &certs, NULL, 0)));
    sslConnectionClose(&connection);
    sslContextClose(&context);
    sslExit();

    say("amiibo %x\n", nfpInitialize(NfpServiceType_User));
    NfcDeviceHandle readers[4];
    s32 count = -1;
    Result rc = nfpListDevices(&count, readers, 4);
    say("leesplaten %x %d\n", rc, count);
    nfpExit();
    return 0;
}
