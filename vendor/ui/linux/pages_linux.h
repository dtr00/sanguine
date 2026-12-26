// Memory by the page, straight from the system, for the renderer's large blocks. It comes zeroed, a page
// nobody wrote takes no room, and it goes back the moment it is freed: malloc keeps blocks this size.
#pragma once
#include <stddef.h>
#include <stdbool.h>
#include <sys/mman.h>
// Linux's number for it, where the headers are older than the kernel.
#ifndef MADV_NOHUGEPAGE
#  define MADV_NOHUGEPAGE 15
#endif

// 'sparse' is for a block only parts of which are written: where the system backs memory with 2 MB pages
// (transparent huge pages set to "always"), one byte written to such a block would take 2 MB.
static inline void *ui_pages_new(size_t size, bool sparse) {
    if (size == 0) return NULL;
    void *p = mmap(NULL, size, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (p == MAP_FAILED) return NULL;
    if (sparse) (void)madvise(p, size, MADV_NOHUGEPAGE);
    return p;
}

static inline void ui_pages_free(void *p, size_t size) {
    if (p && size) (void)munmap(p, size);
}

// Zeroes the first 'size' bytes of a block from ui_pages_new by giving their whole pages back.
static inline void ui_pages_clear(void *p, size_t size) {
    size_t whole = (size + 4095u) & ~(size_t)4095u;
    if (p && whole) (void)madvise(p, whole, MADV_DONTNEED);
}
