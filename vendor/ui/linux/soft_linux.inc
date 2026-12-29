// Processor-only renderer for ui on Linux: ../soft_raster.inc draws into shared memory the desktop
// reads, with no graphics driver loaded. This file owns the memory and hands it over.
#include <math.h>
#include <pthread.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <poll.h>
#include <unistd.h>
#include <malloc.h>
#include <sys/mman.h>
#include <wayland-client.h>
#include <xcb/xcb.h>
#include "../ui_clips.h"
#include "letters_linux.h"
#include "faces_linux.h"
#include "pages_linux.h"

// What this host keeps besides (soft_types.inc).
typedef struct {
    UiSurfaceKind        kind;
    struct wl_display   *dpy;
    struct wl_surface   *surf;
    struct wl_event_queue *queue;
    struct wl_shm       *shm;
    xcb_connection_t    *xc;
    xcb_window_t         xwin;
    xcb_gcontext_t       xgc;
    uint8_t              xdepth;
    uint32_t            *xtmp;       // X11's rows of a changed part, packed for sending
    size_t               xtmp_size;
} SoftHost;
#include "../soft_types.inc"

static uint64_t now_ns(void) {
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return (uint64_t)ts.tv_sec * 1000000000uLL + (uint64_t)ts.tv_nsec;
}

#include "../soft_raster.inc"

// ---- pictures shared with the desktop ----
static void buf_release(void *d, struct wl_buffer *b) { (void)b; ((SoftBuf *)d)->busy = false; }
static const struct wl_buffer_listener buf_l = { .release = buf_release };

static void drop_buf(SoftBuf *b) {
    if (b->wl) wl_buffer_destroy(b->wl);
    ui_pages_free(b->px, b->size);
    free(b->hash);
    drop_roll(&b->roll);
    memset(b, 0, sizeof(*b));
}

static bool make_buf(UiGpu *g, SoftBuf *b) {
    size_t size = (size_t)g->px_w * g->px_h * 4u;
    memset(b, 0, sizeof(*b));
    b->hash = calloc((size_t)g->rows * g->cols, sizeof(uint64_t));
    if (!b->hash) return false;
    if (g->os.kind == UI_SURFACE_WAYLAND) {
        int fd = memfd_create("ui-window", MFD_CLOEXEC);
        if (fd < 0) goto fail;
        if (ftruncate(fd, (off_t)size) < 0) { close(fd); goto fail; }
        void *p = mmap(NULL, size, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
        if (p == MAP_FAILED) { close(fd); goto fail; }
        struct wl_shm_pool *pool = wl_shm_create_pool(g->os.shm, fd, (int32_t)size);
        b->wl = pool ? wl_shm_pool_create_buffer(pool, 0, (int32_t)g->px_w, (int32_t)g->px_h, (int32_t)g->px_w * 4,
            g->transparent ? WL_SHM_FORMAT_ARGB8888 : WL_SHM_FORMAT_XRGB8888) : NULL;
        if (pool) wl_shm_pool_destroy(pool);
        close(fd);
        if (!b->wl) { munmap(p, size); goto fail; }
        wl_buffer_add_listener(b->wl, &buf_l, b);
        b->px = p;
    } else if (!(b->px = ui_pages_new(size, false))) goto fail;
    b->size = size; b->w = g->px_w; b->h = g->px_h; b->used = true;
    return true;
fail:
    free(b->hash);
    memset(b, 0, sizeof(*b));
    return false;
}

// A picture the desktop is not reading: the one drawn last if it can be, so little needs redrawing.
static SoftBuf *take_buf(UiGpu *g) {
    if (g->os.queue) wl_display_dispatch_queue_pending(g->os.dpy, g->os.queue);
    for (int pass = 0; pass < 50; pass++) {
        int pick = -1, empty = -1;
        for (int k = 0; k < MAX_BUFS; k++) {
            int i = (g->front + k) % MAX_BUFS;
            SoftBuf *b = &g->bufs[i];
            if (b->used && !b->busy && (b->w != g->px_w || b->h != g->px_h)) drop_buf(b);
            if (!b->used) { if (empty < 0) empty = i; }
            else if (!b->busy && pick < 0) pick = i;
        }
        if (pick < 0 && empty >= 0) { if (!make_buf(g, &g->bufs[empty])) return NULL; pick = empty; }
        if (pick >= 0) {
            for (int i = 0; i < MAX_BUFS; i++) {
                SoftBuf *b = &g->bufs[i];
                if (i == pick) b->idle = 0;
                else if (b->used && !b->busy && ++b->idle > IDLE_BUF_FRAMES) drop_buf(b);
            }
            g->front = pick;
            return &g->bufs[pick];
        }
        // Every picture is still being read: wait a moment for one to come back.
        wl_display_flush(g->os.dpy);
        if (wl_display_prepare_read_queue(g->os.dpy, g->os.queue) == 0) {
            struct pollfd p = { .fd = wl_display_get_fd(g->os.dpy), .events = POLLIN };
            if (poll(&p, 1, 5) > 0) wl_display_read_events(g->os.dpy); else wl_display_cancel_read(g->os.dpy);
        }
        if (wl_display_dispatch_queue_pending(g->os.dpy, g->os.queue) < 0) return NULL;
    }
    return NULL;
}

static void on_global(void *d, struct wl_registry *r, uint32_t name, const char *iface, uint32_t ver) {
    (void)ver;
    if (!strcmp(iface, "wl_shm")) ((UiGpu *)d)->os.shm = wl_registry_bind(r, name, &wl_shm_interface, 1);
}
static void on_global_gone(void *d, struct wl_registry *r, uint32_t name) { (void)d; (void)r; (void)name; }
static const struct wl_registry_listener soft_reg_l = { .global = on_global, .global_remove = on_global_gone };

static bool open_wl(UiGpu *g) {
    g->os.queue = wl_display_create_queue(g->os.dpy);
    struct wl_display *w = g->os.queue ? wl_proxy_create_wrapper(g->os.dpy) : NULL;
    if (!w) return false;
    wl_proxy_set_queue((struct wl_proxy *)w, g->os.queue);
    struct wl_registry *r = wl_display_get_registry(w);
    wl_proxy_wrapper_destroy(w);
    if (!r) return false;
    wl_registry_add_listener(r, &soft_reg_l, g);
    int n = wl_display_roundtrip_queue(g->os.dpy, g->os.queue);
    wl_registry_destroy(r);
    return n >= 0 && g->os.shm;
}

static bool open_x11(UiGpu *g) {
    xcb_get_geometry_reply_t *geo = xcb_get_geometry_reply(g->os.xc, xcb_get_geometry(g->os.xc, g->os.xwin), NULL);
    if (!geo) return false;
    g->os.xdepth = geo->depth;
    free(geo);
    g->os.xgc = xcb_generate_id(g->os.xc);
    xcb_create_gc(g->os.xc, g->os.xgc, g->os.xwin, 0, NULL);
    return true;
}

static void damage_rect(UiGpu *g, void *ctx, int x0, int y0, int x1, int y1) {
    SoftBuf *b = ctx;
    if (g->os.kind == UI_SURFACE_WAYLAND) {
        if (wl_surface_get_version(g->os.surf) >= WL_SURFACE_DAMAGE_BUFFER_SINCE_VERSION) wl_surface_damage_buffer(g->os.surf, x0, y0, x1 - x0, y1 - y0);
        else wl_surface_damage(g->os.surf, 0, 0, INT32_MAX, INT32_MAX);
        return;
    }
    // X11 takes one request of limited size at a time, in rows packed to the rectangle's width.
    int w = x1 - x0, step = maxi((int)((xcb_get_maximum_request_length(g->os.xc) * 4u - 64u) / ((size_t)w * 4u)), 1);
    if (step > 64) step = 64;
    size_t need = (size_t)w * (size_t)step * 4u;
    if (need > g->os.xtmp_size) {
        free(g->os.xtmp);
        g->os.xtmp_size = (g->os.xtmp = malloc(need)) ? need : 0;
        if (!g->os.xtmp) return;
    }
    uint32_t *tmp = g->os.xtmp;
    for (int y = y0; y < y1; y += step) {
        int n = mini(step, y1 - y);
        for (int r = 0; r < n; r++) memcpy(tmp + (size_t)r * (size_t)w, b->px + (size_t)(y + r) * g->px_w + x0, (size_t)w * 4u);
        xcb_put_image(g->os.xc, XCB_IMAGE_FORMAT_Z_PIXMAP, g->os.xwin, g->os.xgc, (uint16_t)w, (uint16_t)n, (int16_t)x0, (int16_t)y, 0, g->os.xdepth, (uint32_t)w * (uint32_t)n * 4u, (uint8_t *)tmp);
    }
}

static uint32_t show_buf(UiGpu *g, SoftBuf *b) {
    uint32_t changed = 0;
    if (g->os.kind == UI_SURFACE_WAYLAND) {
        wl_surface_attach(g->os.surf, b->wl, 0, 0);
        changed = each_changed(g, g->shown, damage_rect, b);
        wl_surface_commit(g->os.surf);
        b->busy = true;
        wl_display_flush(g->os.dpy);
    } else if (g->os.kind == UI_SURFACE_XCB) {
        changed = each_changed(g, g->shown, damage_rect, b);
        xcb_flush(g->os.xc);
    }
    return changed;
}

// Fonts' pages and faces come back as letters need them.
static void host_rest(UiGpu *g) {
#if UI_LINUX_HAS_TEXT
    ui_letters_rest();
    ui_faces_rest();
#endif
    free(g->os.xtmp);
    g->os.xtmp = NULL; g->os.xtmp_size = 0;
    if (g->os.queue) wl_display_dispatch_queue_pending(g->os.dpy, g->os.queue);
}
static void host_rest_unseen(void) {
#if UI_LINUX_HAS_TEXT
    ui_fonts_rest();
#endif
}
static void host_give_back(void) {
#ifdef __GLIBC__
    // Freed blocks lie scattered over the heap, which only gives back its end by itself.
    malloc_trim(0);
#endif
}
// Its frame is on the way: the 7 ms Fontconfig takes to load pass unnoticed now, and would
// not in the frame that first shows a letter of another script.
static void seen_again(void) {
#if UI_LINUX_HAS_TEXT
    if (ui_fonts_begin()) ui_fonts_end();
#endif
}

#include "draw_shared.inc"
#include "../soft_scene.inc"

UiGpu *ui_gpu_create(const UiSurface *surf, uint32_t width_pt, uint32_t height_pt, float scale) {
    UiGpu *g = calloc(1, sizeof(*g));
    if (!g) return NULL;
    make_tables();
    g->os.kind = surf ? surf->kind : UI_SURFACE_HEADLESS;
    g->max_dim = SOFT_MAX_DIM;
    g->width_pt = width_pt ? width_pt : 1u; g->height_pt = height_pt ? height_pt : 1u;
    g->scale = isfinite(scale) && scale >= 0.25f ? scale : 1.0f;
    g->drawn_ns = now_ns();
    bool ok = true;
    if (g->os.kind == UI_SURFACE_WAYLAND) { g->os.dpy = surf->display; g->os.surf = surf->wl_surface; ok = open_wl(g); }
    else if (g->os.kind == UI_SURFACE_XCB) { g->os.xc = surf->display; g->os.xwin = surf->xcb_window; ok = open_x11(g); }
    g->glyphs = ui_pages_new(MAX_GLYPHS * sizeof(GlyphInst), true);
    g->clips = ui_pages_new(MAX_CLIPS * sizeof(ClipRect), true);
    g->imgs = calloc(MAX_IMAGE_INSTS, sizeof(ImageInst));
    g->text = ui_text_create(g->scale);
    if (!ok || !g->glyphs || !g->clips || !g->imgs || !g->text || !configure_targets(g)) {
        fprintf(stderr, "ui: could not build the renderer\n");
        ui_gpu_destroy(g);
        return NULL;
    }
    return g;
}

void ui_gpu_destroy(UiGpu *g) {
    if (!g) return;
#if UI_LINUX_MEASURE_DIRECT_HB
    ui_measure_forget_text(g->text);
#endif
    ui_text_destroy(g->text);
    for (int i = 0; i < MAX_BUFS; i++) drop_buf(&g->bufs[i]);
    for (uint32_t i = 0; i < MAX_IMAGES + UI_MAX_EXTERNAL; i++) drop_image(&g->images[i]);
    if (g->os.shm) wl_shm_destroy(g->os.shm);
    if (g->os.queue) wl_event_queue_destroy(g->os.queue);
    if (g->os.xgc) xcb_free_gc(g->os.xc, g->os.xgc);
    free(g->quads); free(g->tris); free(g->strokes); free(g->imgs);
    ui_pages_free(g->glyphs, MAX_GLYPHS * sizeof(GlyphInst)); ui_pages_free(g->clips, MAX_CLIPS * sizeof(ClipRect));
    free(g->cmds); free(g->want); free(g->shown); free(g->listed); free(g->os.xtmp);
    drop_layers(g);
    drop_roll(&g->roll_spare);
    free(g->lines);
    free(g);
}

bool ui_gpu_post_next(UiGpu *g, UiLinuxPostPass fn, void *ctx) { (void)g; (void)fn; (void)ctx; return false; }

void ui_gpu_enable_transparency(UiGpu *g) {
    if (!g || g->transparent) return;
    g->transparent = true;
    for (int i = 0; i < MAX_BUFS; i++) if (!g->bufs[i].busy) drop_buf(&g->bufs[i]);
}

uint32_t ui_gpu_max_dim(const UiGpu *g) { return g ? g->max_dim : UI_MAX_IMAGE_DIM; }

void ui_gpu_fit(UiGpu *g, uint32_t px_w, uint32_t px_h) { if (g) { g->fit_w = px_w; g->fit_h = px_h; } }

void ui_gpu_resize(UiGpu *g, uint32_t width_pt, uint32_t height_pt, float scale) {
    if (!g) return;
    if (width_pt) g->width_pt = width_pt;
    if (height_pt) g->height_pt = height_pt;
    if (isfinite(scale) && scale >= 0.25f && scale != g->scale) { g->scale = scale; ui_text_set_scale(g->text, scale); }
    configure_targets(g);
}

bool ui_gpu_register_face(UiGpu *g, uint32_t face, const uint8_t *spec, uint64_t spec_len, uint32_t weight) {
    if (!g) return false;
    bool ok = ui_text_register_face(g->text, face, spec, spec_len, weight);
#if UI_LINUX_MEASURE_DIRECT_HB
    ui_measure_note_face(g->text, face, spec, spec_len, weight, ok);
#endif
    return ok;
}

uint64_t ui_gpu_render_scene(
    UiGpu *g,
    const TriInst *tris, uint32_t tri_count,
    const QuadInst *quads, uint32_t quad_count,
    const TextRun *runs, uint32_t run_count,
    const uint8_t *text_bytes, uint64_t text_len,
    const StrokeInst *strokes, uint32_t stroke_count,
    const ImageInst *images, uint32_t image_count,
    const ClipRect *clips, uint32_t clip_count,
    float sidebar_w_pt
) {
    return render_scene(g, tris, tri_count, quads, quad_count, runs, run_count, text_bytes, text_len, strokes, stroke_count, images, image_count, clips, clip_count, sidebar_w_pt, true);
}

uint64_t ui_gpu_read_pixels(UiGpu *g, uint8_t *dst, uint64_t cap) {
    if (!g || !dst || !g->bufs[g->front].used) return 0;
    const SoftBuf *b = &g->bufs[g->front];
    if (cap < b->size) return 0;
    memcpy(dst, b->px, b->size);
    return b->size;
}
