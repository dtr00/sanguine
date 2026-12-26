// Chooses which graphics drivers Vulkan may load.
//
// A computer with two graphics chips has a Vulkan driver for each, and by default every one of them
// is loaded into the program, used or not. A window is drawn best by the chip its screen is plugged
// into, so when that chip can be told apart, only its driver is loaded. Whenever the answer is
// unclear (one chip, screens on both, an unknown driver, no matching file) nothing is chosen and
// Vulkan behaves as it always does.
//
// Sanguine's addition to its copy of Blood's ui package; see vendor/README.md.
#ifndef UI_GPU_PICK_H
#define UI_GPU_PICK_H

#include <dirent.h>
#include <limits.h>
#include <stdbool.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>

#define UI_GPU_MAX_DRIVERS 8

// The word a kernel driver's Vulkan library carries in its file name, or NULL when it isn't known.
static const char *ui_gpu_library_word(const char *driver) {
    if (!strcmp(driver, "nvidia")) return "nvidia";
    if (!strcmp(driver, "amdgpu") || !strcmp(driver, "radeon")) return "radeon";
    if (!strcmp(driver, "i915") || !strcmp(driver, "xe")) return "intel";
    if (!strcmp(driver, "nouveau")) return "nouveau";
    return NULL;
}

// Whether `name` is `card<digits>` followed by `tail` ('\0' for a card, '-' for one of its outputs).
static bool ui_gpu_is_card(const char *name, char tail, int *digits) {
    if (strncmp(name, "card", 4) != 0) return false;
    int n = 4;
    while (name[n] >= '0' && name[n] <= '9') n++;
    if (n == 4 || name[n] != tail) return false;
    *digits = n;
    return true;
}

// The kernel driver of the one chip that has a screen, when the computer has more than one kind of
// chip. Writes it to `out` and answers true; answers false when there is nothing to choose.
static bool ui_gpu_screen_driver(const char *drm_root, char *out, size_t cap) {
    char names[UI_GPU_MAX_DRIVERS][64];
    bool screens[UI_GPU_MAX_DRIVERS] = { false };
    int count = 0;
    DIR *dir = opendir(drm_root);
    if (!dir) return false;
    struct dirent *e;
    // Cards first, so an output's card is known when it is met; the folder is read twice.
    for (int pass = 0; pass < 2; pass++) {
        rewinddir(dir);
        while ((e = readdir(dir)) != NULL) {
            int digits = 0;
            char path[PATH_MAX], link[PATH_MAX];
            if (pass == 0 && ui_gpu_is_card(e->d_name, '\0', &digits)) {
                snprintf(path, sizeof path, "%s/%s/device/driver", drm_root, e->d_name);
                ssize_t len = readlink(path, link, sizeof link - 1);
                if (len <= 0) continue;
                link[len] = '\0';
                const char *base = strrchr(link, '/');
                base = base ? base + 1 : link;
                int at = 0;
                while (at < count && strcmp(names[at], base) != 0) at++;
                if (at == count) {
                    if (count == UI_GPU_MAX_DRIVERS || strlen(base) >= sizeof names[0]) { closedir(dir); return false; }
                    strcpy(names[count++], base);
                }
            } else if (pass == 1 && ui_gpu_is_card(e->d_name, '-', &digits)) {
                char status[16] = { 0 };
                snprintf(path, sizeof path, "%s/%s/status", drm_root, e->d_name);
                FILE *f = fopen(path, "r");
                if (!f) continue;
                bool on = fgets(status, sizeof status, f) && strncmp(status, "connected", 9) == 0;
                fclose(f);
                if (!on) continue;
                snprintf(path, sizeof path, "%s/%.*s/device/driver", drm_root, digits, e->d_name);
                ssize_t len = readlink(path, link, sizeof link - 1);
                if (len <= 0) continue;
                link[len] = '\0';
                const char *base = strrchr(link, '/');
                base = base ? base + 1 : link;
                for (int at = 0; at < count; at++) if (!strcmp(names[at], base)) screens[at] = true;
            }
        }
    }
    closedir(dir);
    if (count < 2) return false;
    int chosen = -1;
    for (int at = 0; at < count; at++) {
        if (!screens[at]) continue;
        if (chosen >= 0) return false;
        chosen = at;
    }
    if (chosen < 0 || strlen(names[chosen]) >= cap) return false;
    strcpy(out, names[chosen]);
    return true;
}

// Adds to `out` (a ':'-separated list) every Vulkan driver file in `dir` whose library is named after
// `word`. Answers false only when the list would not fit.
static bool ui_gpu_add_driver_files(const char *dir_path, const char *word, char *out, size_t cap) {
    DIR *dir = opendir(dir_path);
    if (!dir) return true;
    struct dirent *e;
    bool fits = true;
    while (fits && (e = readdir(dir)) != NULL) {
        size_t n = strlen(e->d_name);
        if (n < 6 || strcmp(e->d_name + n - 5, ".json") != 0) continue;
        char path[PATH_MAX], text[4096];
        snprintf(path, sizeof path, "%s/%s", dir_path, e->d_name);
        FILE *f = fopen(path, "r");
        if (!f) continue;
        size_t got = fread(text, 1, sizeof text - 1, f);
        fclose(f);
        text[got] = '\0';
        const char *lib = strstr(text, "\"library_path\"");
        if (!lib) continue;
        const char *end = strchr(lib, '\n');
        const char *hit = strstr(lib, word);
        if (!hit || (end && hit > end)) continue;
        size_t have = strlen(out);
        if (have + strlen(path) + 2 > cap) { fits = false; break; }
        if (have) out[have++] = ':';
        strcpy(out + have, path);
    }
    closedir(dir);
    return fits;
}

// The Vulkan driver files for the chip with the screen, as a ':'-separated list in `out`. Answers
// false, leaving Vulkan alone, unless exactly one chip of several has a screen and its files exist.
static bool ui_gpu_pick(const char *drm_root, const char *const *driver_dirs, char *out, size_t cap) {
    char driver[64];
    if (cap == 0) return false;
    out[0] = '\0';
    if (!ui_gpu_screen_driver(drm_root, driver, sizeof driver)) return false;
    const char *word = ui_gpu_library_word(driver);
    if (!word) return false;
    for (int i = 0; driver_dirs[i]; i++) {
        if (!ui_gpu_add_driver_files(driver_dirs[i], word, out, cap)) { out[0] = '\0'; return false; }
    }
    return out[0] != '\0';
}

#endif
