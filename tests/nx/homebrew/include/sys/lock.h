#pragma once
/* Slotsoorten zoals libnx ze verwacht. */
#include <stdint.h>
typedef uint32_t _LOCK_T;
struct __lock_t { _LOCK_T lock; uint32_t thread_tag; uint32_t counter; };
typedef struct __lock_t _LOCK_RECURSIVE_T;
typedef uint32_t _COND_T;
#ifdef __cplusplus
extern "C" {
#endif
void __syscall_lock_acquire(_LOCK_T *lock);
int  __syscall_lock_try_acquire(_LOCK_T *lock);
void __syscall_lock_release(_LOCK_T *lock);
void __syscall_lock_acquire_recursive(_LOCK_RECURSIVE_T *lock);
int  __syscall_lock_try_acquire_recursive(_LOCK_RECURSIVE_T *lock);
void __syscall_lock_release_recursive(_LOCK_RECURSIVE_T *lock);
#ifdef __cplusplus
}
#endif
#define __LOCK_INITIALIZER 0
#define __LOCK_INITIALIZER_RECURSIVE {0,0,0}
#define __LOCK_INIT(class,lock) class _LOCK_T lock = 0;
#define __LOCK_INIT_RECURSIVE(class,lock) class _LOCK_RECURSIVE_T lock = {0,0,0};
#define __lock_init(l) ((l) = 0)
#define __lock_init_recursive(l) ((l).lock=(l).thread_tag=(l).counter=0)
#define __lock_close(l) ((void)0)
#define __lock_close_recursive(l) ((void)0)
#define __lock_acquire(l) __syscall_lock_acquire(&(l))
#define __lock_acquire_recursive(l) __syscall_lock_acquire_recursive(&(l))
#define __lock_try_acquire(l) __syscall_lock_try_acquire(&(l))
#define __lock_try_acquire_recursive(l) __syscall_lock_try_acquire_recursive(&(l))
#define __lock_release(l) __syscall_lock_release(&(l))
#define __lock_release_recursive(l) __syscall_lock_release_recursive(&(l))
