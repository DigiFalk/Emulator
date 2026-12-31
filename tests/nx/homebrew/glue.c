/* Verbindt newlib met libnx, zoals devkitPro dat doet, maar alleen het nodige. */
#include <errno.h>
#include <string.h>
#include <stdlib.h>
#include <fcntl.h>
#include <sys/iosupport.h>
#include <sys/lock.h>
#include <sys/time.h>

void *compat_device_data;
const devoptab_t *devoptab_list[STD_MAX];
static int default_device = -1;
static __handle handles[64];
static char *break_at;
char *fake_heap_start, *fake_heap_end;

void *_sbrk(ptrdiff_t n) {
    if (!break_at) break_at = fake_heap_start;
    if (n > fake_heap_end - break_at) { errno = ENOMEM; return (void *)-1; }
    char *old = break_at; break_at += n; return old;
}
int AddDevice(const devoptab_t *d) {
    for (int i = 0; i < STD_MAX; i++) {
        if (i > STD_ERR && (!devoptab_list[i] || !strcmp(devoptab_list[i]->name, d->name))) { devoptab_list[i] = d; return i; }
    }
    return -1;
}
int FindDevice(const char *name) {
    const char *colon = strchr(name, ':');
    if (!colon) return default_device;
    for (int i = STD_ERR + 1; i < STD_MAX; i++)
        if (devoptab_list[i] && strlen(devoptab_list[i]->name) == colon - name && !strncmp(devoptab_list[i]->name, name, colon - name)) return i;
    return -1;
}
int RemoveDevice(const char *name) { int i = FindDevice(name); if (i < 0) return -1; devoptab_list[i] = 0; return 0; }
void setDefaultDevice(int d) { default_device = d; }
const devoptab_t *GetDeviceOpTab(const char *name) { int i = FindDevice(name); return i < 0 ? 0 : devoptab_list[i]; }
__handle *__get_handle(int fd) { return fd >= 3 && fd < 64 && handles[fd].refcount ? &handles[fd] : 0; }
int __alloc_handle(int device) {
    for (int i = 3; i < 64; i++) if (!handles[i].refcount) {
        size_t n = devoptab_list[device]->structSize;
        void *p = calloc(1, n ? n : 1);
        if (!p) break;
        handles[i] = (__handle){device, 1, p};
        return i;
    }
    errno = ENOMEM; return -1;
}
void __release_handle(int fd) { __handle *h = __get_handle(fd); if (h) { free(h->fileStruct); memset(h, 0, sizeof *h); } }

static const devoptab_t *of(int fd, void **file) {
    __handle *h = __get_handle(fd);
    const devoptab_t *d = fd < 3 ? devoptab_list[fd] : h ? devoptab_list[h->device] : 0;
    *file = h ? h->fileStruct : 0;
    if (d) compat_device_data = d->deviceData; else errno = EBADF;
    return d;
}
#define CALL(op, ...) (d && d->op ? d->op(_REENT, __VA_ARGS__) : (errno = ENOSYS, -1))
ssize_t _write(int fd, const void *p, size_t n) { void *f; const devoptab_t *d = of(fd, &f); return CALL(write_r, f, p, n); }
ssize_t _read(int fd, void *p, size_t n) { void *f; const devoptab_t *d = of(fd, &f); return CALL(read_r, f, p, n); }
off_t _lseek(int fd, off_t o, int w) { void *f; const devoptab_t *d = of(fd, &f); return CALL(seek_r, f, o, w); }
int _fstat(int fd, struct stat *st) {
    void *f; const devoptab_t *d = of(fd, &f);
    if (fd < 3) { memset(st, 0, sizeof *st); st->st_mode = S_IFCHR; return 0; }
    return CALL(fstat_r, f, st);
}
int _isatty(int fd) { return fd < 3; }
int _close(int fd) { void *f; const devoptab_t *d = of(fd, &f); int r = CALL(close_r, f); __release_handle(fd); return r; }
static const devoptab_t *path(const char *p) { const devoptab_t *d = GetDeviceOpTab(p); if (d) compat_device_data = d->deviceData; else errno = ENODEV; return d; }
int _open(const char *p, int flags, int mode) {
    const devoptab_t *d = path(p);
    if (!d) return -1;
    int fd = __alloc_handle(FindDevice(p));
    if (fd < 0) return -1;
    if (d->open_r(_REENT, handles[fd].fileStruct, p, flags, mode) < 0) { __release_handle(fd); return -1; }
    return fd;
}
int _stat(const char *p, struct stat *st) { const devoptab_t *d = path(p); return CALL(stat_r, p, st); }
int _unlink(const char *p) { const devoptab_t *d = path(p); return CALL(unlink_r, p); }
int _link(const char *a, const char *b) { errno = ENOSYS; return -1; }
int mkdir(const char *p, mode_t m) { const devoptab_t *d = path(p); return CALL(mkdir_r, p, m); }
int _rename(const char *a, const char *b) { const devoptab_t *d = path(a); return CALL(rename_r, a, b); }
int _getpid(void) { return 1; }
int _kill(int pid, int sig) { errno = ENOSYS; return -1; }
void __syscall_exit(int);
void _exit(int rc) { __syscall_exit(rc); for (;;); }
int __syscall_gettod_r(struct _reent *, struct timeval *, struct timezone *);
int _gettimeofday(struct timeval *tv, void *tz) { return __syscall_gettod_r(_REENT, tv, tz); }
int __syscall_clock_gettime(clockid_t, struct timespec *);
int clock_gettime(clockid_t c, struct timespec *t) { return __syscall_clock_gettime(c, t); }
clock_t _times(void *b) { return -1; }
void _init(void) {} void _fini(void) {}
int chdir(const char *p) { const devoptab_t *d = path(p); return CALL(chdir_r, p); }
int rmdir(const char *p) { const devoptab_t *d = path(p); return CALL(rmdir_r, p); }
