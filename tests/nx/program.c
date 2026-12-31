// Gewone C-code als test: hashing, sorteren, matrices, geheugen, vertakkingen, recursie.
typedef unsigned char u8; typedef unsigned int u32; typedef unsigned long u64;
void emit(const void *, u64);
void *memcpy(void *d, const void *s, u64 n) { u8 *a = d; const u8 *b = s; while (n--) *a++ = *b++; return d; }
void *memset(void *d, int c, u64 n) { u8 *a = d; while (n--) *a++ = c; return d; }
static void hex(const char *name, u64 v) {
    char s[64]; int n = 0;
    while (*name) s[n++] = *name++;
    for (int i = 60; i >= 0; i -= 4) s[n++] = "0123456789abcdef"[v >> i & 15];
    s[n++] = '\n'; emit(s, n);
}
static u64 seed = 88172645463325252ul;
static u64 rnd(void) { seed ^= seed << 13; seed ^= seed >> 7; seed ^= seed << 17; return seed; }
static u32 table[256]; static int nums[2000]; static float fa[256], fb[256], fc[256]; static double m[24][24], k[24][24], r[24][24];
static u8 bytes[4096]; static short sh[1024];
static void quick(int *a, int lo, int hi) {
    if (lo >= hi) return;
    int p = a[(lo + hi) / 2], i = lo, j = hi;
    while (i <= j) { while (a[i] < p) i++; while (a[j] > p) j--; if (i <= j) { int t = a[i]; a[i++] = a[j]; a[j--] = t; } }
    quick(a, lo, j); quick(a, i, hi);
}
static u64 fib(int n) { return n < 2 ? n : fib(n - 1) + fib(n - 2); }
static int choose(int v) {
    switch (v) { case 0: return 7; case 1: return -3; case 2: return v * 11; case 3: return 99; case 4: return v << 9; case 5: return 1; case 6: return 1234; default: return v ^ 0x55; }
}
static u64 bits(double d) { u64 v; __builtin_memcpy(&v, &d, 8); return v; }
void main(void) {
    const char hello[] = "Hallo van de eigen Switch-kern!\n"; emit(hello, sizeof hello - 1);
    for (u32 i = 0; i < 256; i++) { u32 c = i; for (int j = 0; j < 8; j++) c = c & 1 ? c >> 1 ^ 0xEDB88320 : c >> 1; table[i] = c; }
    for (int i = 0; i < 4096; i++) bytes[i] = rnd();
    u32 crc = ~0u; for (int i = 0; i < 4096; i++) crc = crc >> 8 ^ table[(crc ^ bytes[i]) & 255]; hex("crc32    ", ~crc);
    for (int i = 0; i < 2000; i++) nums[i] = rnd(); quick(nums, 0, 1999);
    u64 h = 0; int sorted = 1; for (int i = 0; i < 2000; i++) { h = h * 31 + (u32)nums[i]; if (i && nums[i - 1] > nums[i]) sorted = 0; } hex("sorteren ", h ^ (u64)!sorted << 63);
    for (int i = 0; i < 24; i++) for (int j = 0; j < 24; j++) { m[i][j] = (i * 7 % 5) + j * 0.37; k[i][j] = 1.0 / (i + j + 1); }
    for (int i = 0; i < 24; i++) for (int j = 0; j < 24; j++) { double s = 0; for (int l = 0; l < 24; l++) s += m[i][l] * k[l][j]; r[i][j] = s; }
    double t = 0; for (int i = 0; i < 24; i++) t += r[i][i] - r[i][23 - i]; hex("matrix   ", bits(t));
    for (int i = 0; i < 256; i++) { fa[i] = (int)rnd() / 65536.0f; fb[i] = i * 0.25f - 9; }
    for (int i = 0; i < 256; i++) fc[i] = __builtin_sqrtf(fa[i] * fa[i] + fb[i]) / (fb[i] + 100) ;
    float fs = 0; for (int i = 0; i < 256; i++) if (fc[i] == fc[i]) fs += fc[i]; hex("floats   ", bits(fs));
    for (int i = 0; i < 1024; i++) sh[i] = bytes[i] * 3 - bytes[4095 - i];
    int dot = 0, mx = -99999; for (int i = 0; i < 1023; i++) { dot += sh[i] * sh[i + 1]; if (sh[i] > mx) mx = sh[i]; } hex("vectoren ", (u64)(u32)dot << 32 | (u32)mx);
    hex("recursie ", fib(24));
    u64 sw = 0; for (int i = 0; i < 500; i++) sw = sw * 3 + choose(rnd() % 9); hex("switch   ", sw);
    u64 dv = 0; for (int i = 0; i < 500; i++) { long a = rnd(), b = (int)rnd(); dv += a / b ^ a % b; dv ^= rnd() / (rnd() | 1) + (u32)rnd() % 1000u; } hex("delen    ", dv);
    static u64 at; for (int i = 0; i < 100; i++) __atomic_fetch_add(&at, i, __ATOMIC_SEQ_CST); hex("atomics  ", at);
}
