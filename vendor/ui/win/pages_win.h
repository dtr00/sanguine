// Memory by the page, straight from the system, as ../linux/pages_linux.h does it: zeroed, a page nobody wrote takes no
// room, and it goes back the moment it is freed.
#pragma once
#include <windows.h>
#include <stdbool.h>
#include <stddef.h>

static inline void *ui_pages_new(size_t size, bool sparse) {
    (void)sparse;
    return size ? VirtualAlloc(NULL, size, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) : NULL;
}
static inline void ui_pages_free(void *p, size_t size) {
    (void)size;
    if (p) (void)VirtualFree(p, 0, MEM_RELEASE);
}
// Zeroes the first 'size' bytes of a block from ui_pages_new by giving their pages back. False when they couldn't be had again.
static inline bool ui_pages_clear(void *p, size_t size) {
    return !p || !size || (VirtualFree(p, size, MEM_DECOMMIT) && VirtualAlloc(p, size, MEM_COMMIT, PAGE_READWRITE));
}
