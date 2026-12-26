// What the window asks of the kernel and of glibc's allocator, once, before anything is allocated, so
// that memory it has let go of goes back to the system.
#define _GNU_SOURCE
#include <malloc.h>
#include <pthread.h>
#include <stdint.h>
#include <sys/mman.h>
#include <sys/prctl.h>
#include <unistd.h>

__attribute__((constructor)) static void keep_memory_small(void) {
    // Where the system's setting is "always", the kernel backs a region with whole 2 MB pages when the
    // first byte of it is used: a table or a picture that needs 100 KB then holds 2 MB. The programs
    // this one starts keep the setting, so the engine puts it back for the ones that aren't Sanguine's.
    prctl(PR_SET_THP_DISABLE, 1, 0, 0, 0);
#ifdef __GLIBC__
    // Left alone, glibc raises this limit to the largest block freed so far (up to 32 MB), and from
    // then on a frame's picture or a decoded cover is cut from the heap and leaves a hole behind
    // when freed. Set, it stays: every block this big has pages of its own and they go back at once.
    mallopt(M_MMAP_THRESHOLD, 32 * 1024);
    // How much free memory the top of the heap may keep, and how much more than asked it grows by.
    mallopt(M_TRIM_THRESHOLD, 64 * 1024);
    mallopt(M_TOP_PAD, 16 * 1024);
#endif
}

// `ui.rest_thread_stack`: gives back the calling thread's stack pages below where it stands. A worker
// that decoded a JPEG keeps the 182 KB its deepest frame wrote for as long as it lives otherwise.
void blood_linux_rest_stack(void) {
    pthread_attr_t attr;
    if (pthread_getattr_np(pthread_self(), &attr) != 0) return;
    void *base = NULL;
    size_t size = 0, guard = 0;
    int ok = pthread_attr_getstack(&attr, &base, &size) == 0 && pthread_attr_getguardsize(&attr, &guard) == 0;
    pthread_attr_destroy(&attr);
    if (!ok || !base) return;
    uintptr_t page = (uintptr_t)sysconf(_SC_PAGESIZE);
    uintptr_t low = ((uintptr_t)base + guard + page - 1) & ~(page - 1);
    // Two pages below the one this frame is in stay, for the calls below it, madvise's among them.
    uintptr_t here = (uintptr_t)__builtin_frame_address(0) & ~(page - 1);
    if (here < low + 3 * page) return;
    madvise((void *)low, here - 2 * page - low, MADV_DONTNEED);
}
