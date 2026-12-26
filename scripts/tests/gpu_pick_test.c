// Checks vendor/ui/linux/gpu_pick.h against made-up computers. Run with scripts/tests/gpu-pick.
#include "../../vendor/ui/linux/gpu_pick.h"
#include <stdlib.h>
#include <sys/stat.h>

static char root[64];
static int failed;

// A card with its driver, and one output that is plugged in or not.
static void card(const char *n, const char *driver, const char *status) {
    char cmd[4096];
    snprintf(cmd, sizeof cmd, "mkdir -p %s/drm/card%s/device %s/drm/card%s-DP-1 %s/drivers/%s && ln -s ../../../drivers/%s %s/drm/card%s/device/driver && echo %s > %s/drm/card%s-DP-1/status && ln -s ../card%s/device %s/drm/card%s-DP-1/device",
        root, n, root, n, root, driver, driver, root, n, status, root, n, n, root, n);
    if (system(cmd) != 0) exit(2);
}

static void manifest(const char *name, const char *library) {
    char path[512];
    snprintf(path, sizeof path, "%s/icd/%s", root, name);
    FILE *f = fopen(path, "w");
    fprintf(f, "{\n  \"file_format_version\": \"1.0.1\",\n  \"ICD\": {\n    \"library_path\": \"%s\",\n    \"api_version\": \"1.4.0\"\n  }\n}\n", library);
    fclose(f);
}

static void reset(void) {
    char cmd[1024];
    snprintf(cmd, sizeof cmd, "rm -rf %s && mkdir -p %s/drm %s/icd", root, root, root);
    if (system(cmd) != 0) exit(2);
    manifest("nvidia_icd.json", "libGLX_nvidia.so.0");
    manifest("radeon_icd.json", "/usr/lib/libvulkan_radeon.so");
    manifest("intel_icd.json", "/usr/lib/libvulkan_intel.so");
    manifest("intel_hasvk_icd.json", "/usr/lib/libvulkan_intel_hasvk.so");
    manifest("lvp_icd.json", "/usr/lib/libvulkan_lvp.so");
}

static void expect(const char *what, const char *want) {
    char drm[300], icd[300], out[1024];
    snprintf(drm, sizeof drm, "%s/drm", root);
    snprintf(icd, sizeof icd, "%s/icd", root);
    const char *dirs[] = { "/nonexistent/icd.d", icd, NULL };
    bool got = ui_gpu_pick(drm, dirs, out, sizeof out);
    // Files are listed in the folder's own order, so compare by what must and must not appear.
    bool ok = want ? (got && strstr(out, want) != NULL) : (!got && out[0] == '\0');
    if (!ok) { failed++; printf("FAIL %s: got %s \"%s\", wanted %s\n", what, got ? "yes" : "no", out, want ? want : "nothing"); }
    else printf("ok   %s -> %s\n", what, got ? strrchr(out, '/') ? out + strlen(icd) + 1 : out : "(left alone)");
}

int main(void) {
    snprintf(root, sizeof root, "/tmp/gpu-pick-test-%d", (int)getpid());
    reset(); card("0", "amdgpu", "disconnected"); card("1", "nvidia", "connected");
    expect("desktop: screen on NVIDIA, unused Radeon", "nvidia_icd.json");
    reset(); card("0", "i915", "connected"); card("1", "nvidia", "disconnected");
    expect("laptop: screen on Intel, NVIDIA asleep", "intel_icd.json");
    { char drm[300], icd[300], out[1024]; snprintf(drm, sizeof drm, "%s/drm", root); snprintf(icd, sizeof icd, "%s/icd", root);
      const char *dirs[] = { icd, NULL }; ui_gpu_pick(drm, dirs, out, sizeof out);
      bool both = strstr(out, "intel_icd.json") && strstr(out, "intel_hasvk_icd.json") && !strstr(out, "nvidia") && !strstr(out, "lvp");
      if (!both) { failed++; printf("FAIL both Intel files and nothing else: %s\n", out); } else printf("ok   both Intel files, nothing else\n"); }
    reset(); card("0", "amdgpu", "connected");
    expect("one chip", NULL);
    reset(); card("0", "nvidia", "connected"); card("1", "nvidia", "disconnected");
    expect("two chips of one make", NULL);
    reset(); card("0", "amdgpu", "connected"); card("1", "nvidia", "connected");
    expect("screens on both chips", NULL);
    reset(); card("0", "amdgpu", "disconnected"); card("1", "nvidia", "disconnected");
    expect("no screen found", NULL);
    reset(); card("0", "amdgpu", "disconnected"); card("1", "mystery", "connected");
    expect("unknown driver has the screen", NULL);
    reset(); card("0", "amdgpu", "disconnected"); card("1", "nvidia", "connected");
    { char cmd[400]; snprintf(cmd, sizeof cmd, "rm %s/icd/nvidia_icd.json", root); if (system(cmd)) exit(2); }
    expect("the chosen chip's driver file is missing", NULL);
    { char out[20]; char drm[300], icd[300]; reset(); card("0", "amdgpu", "disconnected"); card("1", "nvidia", "connected");
      snprintf(drm, sizeof drm, "%s/drm", root); snprintf(icd, sizeof icd, "%s/icd", root); const char *dirs[] = { icd, NULL };
      bool got = ui_gpu_pick(drm, dirs, out, sizeof out);
      if (got || out[0]) { failed++; printf("FAIL a list that doesn't fit\n"); } else printf("ok   a list that doesn't fit -> (left alone)\n"); }
    { const char *dirs[] = { NULL }; char out[64];
      if (ui_gpu_pick("/nonexistent/drm", dirs, out, sizeof out)) { failed++; printf("FAIL no /sys\n"); } else printf("ok   no /sys -> (left alone)\n"); }
    char cmd[300]; snprintf(cmd, sizeof cmd, "rm -rf %s", root); if (system(cmd)) return 2;
    printf(failed ? "%d FAILED\n" : "all passed\n", failed);
    return failed ? 1 : 0;
}
