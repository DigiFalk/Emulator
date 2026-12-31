// Leest instructiewoorden van stdin en schrijft per woord 1 als deze CPU ze uitvoert.
#include <setjmp.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <sys/mman.h>
static sigjmp_buf env;
static _Alignas(64) char buf[1024];
static void bad(int s) { (void)s; siglongjmp(env, 1); }
int main(void) {
    struct sigaction a = {.sa_handler = bad, .sa_flags = SA_NODEFER};
    sigaction(SIGILL, &a, 0); sigaction(SIGSEGV, &a, 0); sigaction(SIGBUS, &a, 0); sigaction(SIGTRAP, &a, 0);
    uint32_t *page = mmap(0, 4096, 7, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0), w;
    while (fread(&w, 4, 1, stdin) == 1) {
        page[0] = w; page[1] = 0xd65f03c0; // ret
        __builtin___clear_cache((char *)page, (char *)page + 8);
        volatile char ok = 0;
        if (!sigsetjmp(env, 1)) {
            register void *b asm("x20") = buf + 512; register uint64_t o asm("x21") = 8; register void *p asm("x22") = page;
            asm volatile("blr x22" : "+r"(b), "+r"(o), "+r"(p) : : "x0","x1","x2","x3","x4","x5","x6","x7","x8","x9","x10","x11","x12","x13","x14","x15","x30","memory","cc",
                "v0","v1","v2","v3","v4","v5","v6","v7","v8","v9","v10","v11","v12","v13","v14","v15","v16","v17","v18","v19","v20","v21","v22","v23","v24","v25","v26","v27","v28","v29","v30","v31");
            ok = 1;
        }
        putchar(ok);
    }
}
