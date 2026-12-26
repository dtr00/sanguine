// Loaded into the development copy of Sanguine by scripts/live. It sends every call of the window's
// `turn` through a pointer, and moves that pointer to newer code as it is built. The window, what
// it remembers and the music are left alone. Never part of the app people install.
#define _GNU_SOURCE
#include <dlfcn.h>
#include <link.h>
#include <pthread.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/inotify.h>
#include <sys/mman.h>
#include <unistd.h>

#ifndef MADV_PAGEOUT
#define MADV_PAGEOUT 21
#endif

static char next_file[4096];

static int first_program(struct dl_phdr_info *info, size_t size, void *base) {
    (void)size;
    *(uintptr_t *)base = info->dlpi_addr;
    return 1;
}

// The code that was offered last, and the code that runs.
static char last[4000], running[4000];

// Loads the code named in `next_file`, unless it was the last one loaded, and answers where its `turn` is.
static uintptr_t newest(void) {
    char path[4000];
    unsigned long at;
    FILE *f = fopen(next_file, "r");
    if (!f) return 0;
    int got = fscanf(f, "%lx %3999[^\n]", &at, path);
    fclose(f);
    if (got != 2 || strcmp(path, last) == 0) return 0;
    strcpy(last, path);
    // Never closed: what is on screen may still point into it.
    void *code = dlopen(path, RTLD_NOW | RTLD_LOCAL);
    struct link_map *map;
    if (!code || dlinfo(code, RTLD_DI_LINKMAP, &map) != 0) {
        fprintf(stderr, "live: %s\n", dlerror());
        return 0;
    }
    strcpy(running, path);
    return map->l_addr + at;
}

// Has the kernel take the code that was swapped out of memory: every file of code but the one that runs. It all
// stays loaded, and a page comes back when something still points there. Left alone, each swap kept 6 MB more
// that nothing runs again. The turn under way is still in the code just replaced and brings a third of it back,
// so that one is put away again at the next swap.
static void put_old_code_away(void) {
    char line[4400];
    FILE *maps = fopen("/proc/self/maps", "r");
    if (!maps) return;
    while (fgets(line, sizeof(line), maps)) {
        unsigned long from, to;
        char *file = strrchr(line, '/');
        if (!file || strncmp(file, "/window-", 8) != 0 || strstr(line, running)) continue;
        if (sscanf(line, "%lx-%lx", &from, &to) == 2) madvise((void *)from, to - from, MADV_PAGEOUT);
    }
    fclose(maps);
}

// Sleeps until something is put in the folder of `next_file`, which is how newer code is offered. Where the
// folder can't be watched, it looks 20 times a second.
static void *watch(void *where) {
    char folder[sizeof(next_file)], notes[4096];
    snprintf(folder, sizeof(folder), "%s", next_file);
    char *name = strrchr(folder, '/');
    int watched = -1;
    if (name) {
        *name = 0;
        watched = inotify_init1(IN_CLOEXEC);
        if (watched >= 0 && inotify_add_watch(watched, folder, IN_MOVED_TO | IN_CLOSE_WRITE) < 0) {
            close(watched);
            watched = -1;
        }
    }
    for (;;) {
        uintptr_t code = newest();
        if (code) {
            atomic_store((_Atomic uintptr_t *)where, code);
            put_old_code_away();
        }
        if (watched < 0 || read(watched, notes, sizeof(notes)) <= 0) usleep(50000);
    }
    return NULL;
}

__attribute__((constructor)) static void start(void) {
    const char *next = getenv("SANGUINE_LIVE"), *at = getenv("SANGUINE_LIVE_TURN");
    if (!next || !at) return;
    snprintf(next_file, sizeof(next_file), "%s", next);
    // The engine is started from here and has no use for any of this.
    unsetenv("LD_PRELOAD");
    unsetenv("SANGUINE_LIVE");
    uintptr_t base = 0, code = newest(), page = (uintptr_t)sysconf(_SC_PAGESIZE);
    dl_iterate_phdr(first_program, &base);
    uint8_t *turn = (uint8_t *)(base + strtoul(at, NULL, 16));
    uintptr_t *where = mmap(NULL, page, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (!code || where == MAP_FAILED) return;
    *where = code;
    // movabs $where, %rax; jmp *(%rax)
    uint8_t jump[12] = {0x48, 0xb8, 0, 0, 0, 0, 0, 0, 0, 0, 0xff, 0x20};
    memcpy(jump + 2, &where, 8);
    uint8_t *from = (uint8_t *)((uintptr_t)turn & ~(page - 1));
    if (mprotect(from, 2 * page, PROT_READ | PROT_WRITE | PROT_EXEC) != 0) return;
    memcpy(turn, jump, sizeof(jump));
    mprotect(from, 2 * page, PROT_READ | PROT_EXEC);
    pthread_t thread;
    pthread_create(&thread, NULL, watch, where);
}
