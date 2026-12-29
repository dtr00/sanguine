// The optional WaylandHost extension remains callable on other desktop hosts
// and on Linux builds without the desktop development headers.
#include <stddef.h>
#include <stdint.h>
#ifdef __linux__
#include "ui_linux.h"
#endif

#if !defined(UI_LINUX_HAS_SHELL) || !UI_LINUX_HAS_SHELL
void blood_linux_stage_layer(const void *request, uint64_t count) {
    (void)request; (void)count;
}
uint64_t blood_linux_layer_active(uint64_t handle) {
    (void)handle;
    return 0;
}
#if !defined(_WIN32) && !defined(__APPLE__) // these answer it themselves
uint64_t blood_linux_frame(uint64_t handle, uint64_t act) {
    (void)handle; (void)act;
    return 0;
}
#endif
uint64_t blood_linux_icon(uint64_t handle, const uint8_t *rgba, size_t len, uint64_t side) {
    (void)handle; (void)rgba; (void)len; (void)side;
    return 0;
}
#endif

#ifndef _WIN32
// A window here listens to a file descriptor instead (blood_ui_watch_fd).
void blood_ui_ring_bell(void) {}
#endif

#ifndef __linux__
// `ui.rest_thread_stack` gives nothing back on hosts other than Linux.
void blood_linux_rest_stack(void) {}
#endif
