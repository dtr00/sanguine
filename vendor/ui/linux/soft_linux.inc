// Processor-only renderer for ui on Linux: ../soft_raster.inc draws into shared memory the desktop
// reads, with no graphics driver loaded. This file owns the memory and hands it over.
// The window is split into tiles. Each tile keeps a fingerprint of everything drawn on it, so a
// frame redraws only the tiles whose fingerprint changed: a clock tick costs one small patch.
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

#define MAX_GLYPHS      32768u
#define MAX_CLIPS       16384u
_Static_assert(MAX_CLIPS == UI_CLIP_CAP, "MAX_CLIPS must match ui_clips.h UI_CLIP_CAP");
#define MAX_IMAGE_INSTS 1024u
#define MAX_IMAGES      1024u
#define TILE            32
#define MAX_BUFS        4
#define IDLE_BUF_FRAMES 90u
#define SOFT_MAX_DIM    16384u
// A window that has drawn nothing new for this long rests (ui_gpu_rest).
#define REST_AFTER_NS   10000000000uLL
// A frame that changes less than this share of the window, as the level meter, the song's progress and its clock do
// while music plays, is no sign of use: it neither keeps the window from resting nor wakes it.
#define SMALL_PART      16u
// The places a frame that moves only lines and pulsing boxes draws again (see draw_spots).
#define MAX_SPOTS       16

typedef float V4 __attribute__((vector_size(16), aligned(16)));
typedef struct { float x, y; } V2;

// An opaque picture is kept as three bytes a pixel, without its alpha. A large one takes half of that: a byte of brightness
// for each pixel, and after those two bytes of color for every four, as in the JPEG it came from ('halved', see halved_row).
typedef struct { uint8_t *px; uint32_t w, h; uint64_t gen; bool opaque, halved; } SoftImage;
#define HALVED_LEAST 128u
#define HALVED_MOST  1024u
static size_t image_bytes(uint32_t w, uint32_t h, bool opaque, bool halved) { size_t n = (size_t)w * h; return halved ? n + n / 2u : n * (opaque ? 3u : 4u); }

// The fingerprints of a picture's rows of pixels, one strip of the window after another and 0 where not known, and
// where the strips begin: for moving what scrolled (soft_scroll.inc).
#define ROLL_STRIPS 32
typedef struct { uint64_t *v; int n, h, x[ROLL_STRIPS + 1]; } Roll;

// One picture the desktop can show, and the fingerprint of every tile now in it.
typedef struct {
    struct wl_buffer *wl;
    uint32_t         *px;
    uint64_t         *hash;
    size_t            size;
    uint32_t          w, h, idle;
    bool              busy, used;
    Roll              roll;
} SoftBuf;

enum { C_QUAD, C_TRI, C_IMAGE, C_STROKE, C_GLYPH };
// `layer` is 1 for the first of UiGpu.layers, and 0 for what is drawn straight into the window.
typedef struct { int32_t x0, y0, x1, y1; uint32_t type, ix; int32_t layer; } Cmd;

// What fades as one this frame: all it covers and the box that began it, in pixels, that box's corner in points, how much
// of it shows, of 256, and how far it is from where its picture was drawn. The picture lasts from frame to frame.
#define MAX_LAYERS 3
typedef struct { int x0, y0, x1, y1, bx0, by0, bx1, by1, dx, dy; float x, y; uint32_t alpha; uint64_t hash; } Layer;
typedef struct { uint32_t *px; float x, y; uint64_t hash; } Sheet;

typedef struct { uint64_t key; uint32_t pol; bool set; float t[256]; } InkLut;
typedef struct { int x0, y0, x1, y1; } Spot;

struct UiGpu {
    UiSurfaceKind        kind;
    struct wl_display   *dpy;
    struct wl_surface   *surf;
    struct wl_event_queue *queue;
    struct wl_shm       *shm;
    xcb_connection_t    *xc;
    xcb_window_t         xwin;
    xcb_gcontext_t       xgc;
    uint8_t              xdepth;
    uint32_t             max_dim, width_pt, height_pt, px_w, px_h, cols, rows, fit_w, fit_h;
    float                scale;
    bool                 transparent;
    SoftBuf              bufs[MAX_BUFS];
    int                  front;
    uint64_t            *want, *shown;
    uint64_t            *listed;     // want as the last frame listed it, before the layers were mixed into it
    SoftImage            images[MAX_IMAGES + UI_MAX_EXTERNAL];
    uint64_t             image_gen, atlas_gen;
    UiText              *text;
    QuadInst            *quads;  uint32_t quad_cap;
    TriInst             *tris;   uint32_t tri_cap;
    StrokeInst          *strokes; uint32_t stroke_cap;
    GlyphInst           *glyphs;
    ClipRect            *clips;
    ImageInst           *imgs;
    Cmd                 *cmds;   uint32_t cmd_n, cmd_cap;
    StrokeInst          *lines;  uint32_t line_cap, line_base, line_over; // see lines_moved
    uint64_t             sig, moves;
    Spot                 spots[MAX_SPOTS]; uint32_t spot_n; // see draw_spots
    Layer                layers[MAX_LAYERS]; uint32_t layer_n, layer_w, layer_h;
    Sheet                sheets[MAX_LAYERS];
    uint32_t            *under;      // the window without the layers, kept where they are
    uint64_t            *under_hash;
    uint32_t             icon_run_prefix;
    const StrokeInst    *s_src;
    uint32_t             cn;
    float                ptx, pty;   // points per pixel
    uint32_t            *xtmp;       // X11's rows of a changed part, packed for sending
    size_t               xtmp_size;
    uint64_t             drawn_ns;   // when it last drew something new, or was made
    Roll                 roll_spare;
    bool                 rolled;        // the last frame moved what had scrolled
    bool                 resting, away; // see ui_gpu_rest
};

static uint64_t now_ns(void) {
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return (uint64_t)ts.tv_sec * 1000000000uLL + (uint64_t)ts.tv_nsec;
}

// UI_SOFT_TRACE=1 prints what each frame took, and when the window rests.
static bool soft_trace(void) {
    static int trace = -1;
    if (trace < 0) trace = getenv("UI_SOFT_TRACE") != NULL;
    return trace;
}

#include "../soft_raster.inc"

// UI_SOFT_CHECK=1 draws every frame a second time, all of it afresh, and says when a pixel is not the same.
static bool soft_check(void) {
    static int check = -1;
    if (check < 0) check = getenv("UI_SOFT_CHECK") != NULL;
    return check;
}
static uint64_t check_frame(UiGpu *g, const uint32_t *px) {
    static uint64_t frames;
    size_t n = (size_t)g->px_w * g->px_h;
    uint32_t *all = malloc(n * 4u);
    if (!all) return 0;
    (g->layer_n ? layered_rect : raster_rect)(g, all, 0, 0, (int)g->px_w, (int)g->px_h);
    uint64_t wrong = 0; size_t first = 0;
    for (size_t i = 0; i < n; i++) if (all[i] != px[i] && !wrong++) first = i;
    frames++;
    if (wrong) fprintf(stderr, "check: frame %llu has %llu wrong pixels, the first at %zu, %zu: %08x, not %08x\n",
        (unsigned long long)frames, (unsigned long long)wrong, first % g->px_w, first / g->px_w, px[first], all[first]);
    else if (soft_trace()) fprintf(stderr, "check: frame %llu is right\n", (unsigned long long)frames);
    free(all);
    return wrong;
}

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
    if (g->kind == UI_SURFACE_WAYLAND) {
        int fd = memfd_create("ui-window", MFD_CLOEXEC);
        if (fd < 0) goto fail;
        if (ftruncate(fd, (off_t)size) < 0) { close(fd); goto fail; }
        void *p = mmap(NULL, size, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
        if (p == MAP_FAILED) { close(fd); goto fail; }
        struct wl_shm_pool *pool = wl_shm_create_pool(g->shm, fd, (int32_t)size);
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
    if (g->queue) wl_display_dispatch_queue_pending(g->dpy, g->queue);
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
        wl_display_flush(g->dpy);
        if (wl_display_prepare_read_queue(g->dpy, g->queue) == 0) {
            struct pollfd p = { .fd = wl_display_get_fd(g->dpy), .events = POLLIN };
            if (poll(&p, 1, 5) > 0) wl_display_read_events(g->dpy); else wl_display_cancel_read(g->dpy);
        }
        if (wl_display_dispatch_queue_pending(g->dpy, g->queue) < 0) return NULL;
    }
    return NULL;
}

static bool configure_targets(UiGpu *g) {
    float fw = g->fit_w ? (float)g->fit_w : roundf((float)g->width_pt * g->scale), fh = g->fit_h ? (float)g->fit_h : roundf((float)g->height_pt * g->scale);
    uint32_t pw = !(fw >= 1.0f) ? 1u : (fw > (float)g->max_dim ? g->max_dim : (uint32_t)fw);
    uint32_t ph = !(fh >= 1.0f) ? 1u : (fh > (float)g->max_dim ? g->max_dim : (uint32_t)fh);
    g->ptx = g->fit_w ? 1.0f / g->scale : (float)g->width_pt / (float)pw; g->pty = g->fit_h ? 1.0f / g->scale : (float)g->height_pt / (float)ph;
    if (g->px_w == pw && g->px_h == ph && g->want) return true;
    uint32_t cols = (pw + TILE - 1u) / TILE, rows = (ph + TILE - 1u) / TILE;
    uint64_t *want = calloc((size_t)cols * rows, 8), *shown = calloc((size_t)cols * rows, 8), *listed = calloc((size_t)cols * rows, 8);
    if (!want || !shown || !listed) { free(want); free(shown); free(listed); return false; }
    free(g->want); free(g->shown); free(g->listed);
    g->want = want; g->shown = shown; g->listed = listed; g->cols = cols; g->rows = rows; g->px_w = pw; g->px_h = ph;
    g->sig = 0u;
    return true;
}

static void on_global(void *d, struct wl_registry *r, uint32_t name, const char *iface, uint32_t ver) {
    (void)ver;
    if (!strcmp(iface, "wl_shm")) ((UiGpu *)d)->shm = wl_registry_bind(r, name, &wl_shm_interface, 1);
}
static void on_global_gone(void *d, struct wl_registry *r, uint32_t name) { (void)d; (void)r; (void)name; }
static const struct wl_registry_listener soft_reg_l = { .global = on_global, .global_remove = on_global_gone };

static bool open_wl(UiGpu *g) {
    g->queue = wl_display_create_queue(g->dpy);
    struct wl_display *w = g->queue ? wl_proxy_create_wrapper(g->dpy) : NULL;
    if (!w) return false;
    wl_proxy_set_queue((struct wl_proxy *)w, g->queue);
    struct wl_registry *r = wl_display_get_registry(w);
    wl_proxy_wrapper_destroy(w);
    if (!r) return false;
    wl_registry_add_listener(r, &soft_reg_l, g);
    int n = wl_display_roundtrip_queue(g->dpy, g->queue);
    wl_registry_destroy(r);
    return n >= 0 && g->shm;
}

static bool open_x11(UiGpu *g) {
    xcb_get_geometry_reply_t *geo = xcb_get_geometry_reply(g->xc, xcb_get_geometry(g->xc, g->xwin), NULL);
    if (!geo) return false;
    g->xdepth = geo->depth;
    free(geo);
    g->xgc = xcb_generate_id(g->xc);
    xcb_create_gc(g->xc, g->xgc, g->xwin, 0, NULL);
    return true;
}

UiGpu *ui_gpu_create(const UiSurface *surf, uint32_t width_pt, uint32_t height_pt, float scale) {
    UiGpu *g = calloc(1, sizeof(*g));
    if (!g) return NULL;
    make_tables();
    g->kind = surf ? surf->kind : UI_SURFACE_HEADLESS;
    g->max_dim = SOFT_MAX_DIM;
    g->width_pt = width_pt ? width_pt : 1u; g->height_pt = height_pt ? height_pt : 1u;
    g->scale = isfinite(scale) && scale >= 0.25f ? scale : 1.0f;
    g->drawn_ns = now_ns();
    bool ok = true;
    if (g->kind == UI_SURFACE_WAYLAND) { g->dpy = surf->display; g->surf = surf->wl_surface; ok = open_wl(g); }
    else if (g->kind == UI_SURFACE_XCB) { g->xc = surf->display; g->xwin = surf->xcb_window; ok = open_x11(g); }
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

// A picture has pages of its own, so that one let go gives its memory back at once: among malloc's blocks, hundreds of
// them would leave holes.
static void drop_image(SoftImage *im) {
    ui_pages_free(im->px, image_bytes(im->w, im->h, im->opaque, im->halved));
    memset(im, 0, sizeof(*im));
}

void ui_gpu_destroy(UiGpu *g) {
    if (!g) return;
#if UI_LINUX_MEASURE_DIRECT_HB
    ui_measure_forget_text(g->text);
#endif
    ui_text_destroy(g->text);
    for (int i = 0; i < MAX_BUFS; i++) drop_buf(&g->bufs[i]);
    for (uint32_t i = 0; i < MAX_IMAGES + UI_MAX_EXTERNAL; i++) drop_image(&g->images[i]);
    if (g->shm) wl_shm_destroy(g->shm);
    if (g->queue) wl_event_queue_destroy(g->queue);
    if (g->xgc) xcb_free_gc(g->xc, g->xgc);
    free(g->quads); free(g->tris); free(g->strokes); free(g->imgs);
    ui_pages_free(g->glyphs, MAX_GLYPHS * sizeof(GlyphInst)); ui_pages_free(g->clips, MAX_CLIPS * sizeof(ClipRect));
    free(g->cmds); free(g->want); free(g->shown); free(g->listed); free(g->xtmp);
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

// How long, in milliseconds, until the window should rest if it draws nothing new: 0 when it is time, -1 when
// there is nothing more to put away.
int ui_gpu_rest_due(const UiGpu *g, bool unseen) {
    if (!g || g->away) return -1;
    if (g->resting) return unseen ? 0 : -1;
    uint64_t idle = now_ns() - g->drawn_ns;
    return idle >= REST_AFTER_NS ? 0 : (int)((REST_AFTER_NS - idle) / 1000000uLL) + 1;
}

// Puts away what a window that draws nothing new can do without; fonts' pages and faces come back as letters need
// them. One nobody sees also lets go of its picture, which the desktop has a copy of, the kept shadows and
// Fontconfig's list, and draws all of itself once when seen again. A seen one keeps those: its next frame may be
// a pointer moving over it.
void ui_gpu_rest(UiGpu *g, bool unseen) {
    if (!g || g->away || (g->resting && !unseen)) return;
    g->resting = true;
    for (int i = 0; i < MAX_BUFS; i++) drop_roll(&g->bufs[i].roll);
    drop_roll(&g->roll_spare);
    par_rest();
#if UI_LINUX_HAS_TEXT
    ui_letters_rest();
    ui_faces_rest();
#endif
    free(g->xtmp);
    g->xtmp = NULL; g->xtmp_size = 0;
    if (g->queue) wl_display_dispatch_queue_pending(g->dpy, g->queue);
    for (int i = 0; i < MAX_BUFS; i++) if (i != g->front && g->bufs[i].used && !g->bufs[i].busy) drop_buf(&g->bufs[i]);
    if (unseen) {
        g->away = true;
#if UI_LINUX_HAS_TEXT
        ui_fonts_rest();
#endif
        forget_shadows();
        bool kept = false;
        for (int i = 0; i < MAX_BUFS; i++) {
            if (g->bufs[i].used && !g->bufs[i].busy) drop_buf(&g->bufs[i]);
            kept = kept || g->bufs[i].used;
        }
        // The desktop's copy is all there is now: the next frame hands it the whole window, not what changed in it.
        if (!kept) ui_gpu_retire_swapchain(g);
    }
#ifdef __GLIBC__
    // Freed blocks lie scattered over the heap, which only gives back its end by itself.
    malloc_trim(0);
#endif
    if (soft_trace()) fprintf(stderr, "rest: %s\n", unseen ? "unseen" : "seen");
}

// The desktop dropped the window's picture: the next frame hands all of it over again.
void ui_gpu_retire_swapchain(UiGpu *g) {
    if (g && g->shown) memset(g->shown, 0, (size_t)g->rows * g->cols * 8u);
}

bool ui_gpu_register_face(UiGpu *g, uint32_t face, const uint8_t *spec, uint64_t spec_len, uint32_t weight) {
    if (!g) return false;
    bool ok = ui_text_register_face(g->text, face, spec, spec_len, weight);
#if UI_LINUX_MEASURE_DIRECT_HB
    ui_measure_note_face(g->text, face, spec, spec_len, weight, ok);
#endif
    return ok;
}

uint32_t ui_gpu_upload_image(UiGpu *g, uint32_t image, const uint8_t *rgba, uint64_t len, uint32_t w, uint32_t h) {
    if (!g || !rgba || w == 0 || h == 0 || w > g->max_dim || h > g->max_dim || (uint64_t)w * h * 4u > len) return 0;
    uint32_t slot;
    if (image == 0) {
        for (slot = 0; slot < MAX_IMAGES && g->images[slot].px; slot++) {}
        if (slot == MAX_IMAGES) return 0;
    } else if ((slot = image_index(image)) == UINT32_MAX) return 0;
    size_t n = (size_t)w * h;
    uint8_t all = 255u;
    for (size_t i = 0; i < n; i++) all &= rgba[i * 4u + 3u];
    bool opaque = all == 255u;
    bool halved = opaque && w >= HALVED_LEAST && h >= HALVED_LEAST && w <= HALVED_MOST && h <= HALVED_MOST && !((w | h) & 1u);
    uint8_t *px = ui_pages_new(image_bytes(w, h, opaque, halved), false);
    if (!px) return 0;
    if (halved) halve_image(px, rgba, w, h);
    else if (opaque) for (size_t i = 0; i < n; i++) memcpy(px + i * 3u, rgba + i * 4u, 3u);
    else memcpy(px, rgba, n * 4u);
    drop_image(&g->images[slot]);
    g->images[slot] = (SoftImage){ .px = px, .w = w, .h = h, .gen = ++g->image_gen, .opaque = opaque, .halved = halved };
    return image ? image : slot + 1;
}

void ui_gpu_release_image(UiGpu *g, uint32_t image) {
    uint32_t slot = image_index(image);
    if (!g || slot == UINT32_MAX) return;
    drop_image(&g->images[slot]);
}

UiText *ui_gpu_text(UiGpu *g) { return g ? g->text : NULL; }
void ui_gpu_set_icon_run_prefix(UiGpu *g, uint32_t count) { if (g) g->icon_run_prefix = count; }

#include "draw_shared.inc"

static bool room(void **p, uint32_t *cap, uint64_t need, size_t stride) {
    if (need <= *cap) return true;
    uint64_t c = *cap ? *cap : 256u;
    while (c < need) c *= 2u;
    if (c > UINT32_MAX) return false;
    void *n = aligned_alloc(16, (size_t)c * stride);
    if (!n) return false;
    free(*p);
    *p = n; *cap = (uint32_t)c;
    return true;
}

static void damage_rect(UiGpu *g, void *ctx, int x0, int y0, int x1, int y1) {
    SoftBuf *b = ctx;
    if (g->kind == UI_SURFACE_WAYLAND) {
        if (wl_surface_get_version(g->surf) >= WL_SURFACE_DAMAGE_BUFFER_SINCE_VERSION) wl_surface_damage_buffer(g->surf, x0, y0, x1 - x0, y1 - y0);
        else wl_surface_damage(g->surf, 0, 0, INT32_MAX, INT32_MAX);
        return;
    }
    // X11 takes one request of limited size at a time, in rows packed to the rectangle's width.
    int w = x1 - x0, step = maxi((int)((xcb_get_maximum_request_length(g->xc) * 4u - 64u) / ((size_t)w * 4u)), 1);
    if (step > 64) step = 64;
    size_t need = (size_t)w * (size_t)step * 4u;
    if (need > g->xtmp_size) {
        free(g->xtmp);
        g->xtmp_size = (g->xtmp = malloc(need)) ? need : 0;
        if (!g->xtmp) return;
    }
    uint32_t *tmp = g->xtmp;
    for (int y = y0; y < y1; y += step) {
        int n = mini(step, y1 - y);
        for (int r = 0; r < n; r++) memcpy(tmp + (size_t)r * (size_t)w, b->px + (size_t)(y + r) * g->px_w + x0, (size_t)w * 4u);
        xcb_put_image(g->xc, XCB_IMAGE_FORMAT_Z_PIXMAP, g->xwin, g->xgc, (uint16_t)w, (uint16_t)n, (int16_t)x0, (int16_t)y, 0, g->xdepth, (uint32_t)w * (uint32_t)n * 4u, (uint8_t *)tmp);
    }
}

// All of a frame but its lines, as one number. When it is the last frame's, the list made for that one still stands.
static uint64_t scene_sig(
    const UiGpu *g,
    const TriInst *tris, uint32_t tri_count, const QuadInst *quads, uint32_t quad_count,
    const TextRun *runs, uint32_t run_count, const uint8_t *text_bytes, uint64_t text_len,
    const ImageInst *images, uint32_t image_count, const ClipRect *clips, uint32_t clip_count,
    uint32_t icon_runs, float sidebar_w_pt
) {
    uint64_t h = mix64(g->atlas_gen, (uint64_t)g->px_w << 32 | g->px_h);
    h = mix64(h, (uint64_t)icon_runs << 1 | (g->transparent ? 1u : 0u));
    h = hash_of(mix64(h, tri_count), tris, (size_t)tri_count * sizeof(TriInst));
    h = mix64(h, quad_count);
    // How strong the boxes that pulse are doesn't count, as that of the lines doesn't: see boxes_pulsed.
    for (uint32_t i = 0, from = 0; i <= quad_count; i++) {
        if (i < quad_count && !(quads[i].flags & UI_FLAG_PULSE)) continue;
        h = hash_of(h, quads + from, (size_t)(i - from) * sizeof(QuadInst));
        from = i + 1u;
        if (i == quad_count) break;
        QuadInst q = quads[i];
        q.fill = q.border = (blood_f16x4){ 0 };
        h = hash_of(h, &q, sizeof(q));
    }
    if (runs) h = hash_of(mix64(h, run_count), runs, (size_t)run_count * sizeof(TextRun));
    if (text_bytes) h = hash_of(mix64(h, text_len), text_bytes, (size_t)text_len);
    if (clips) h = hash_of(mix64(h, clip_count), clips, (size_t)clip_count * sizeof(ClipRect));
    h = hash_of(h, &sidebar_w_pt, sizeof(sidebar_w_pt));
    h = mix64(h, image_count);
    // A picture can be let go or replaced while the box that shows it stays.
    for (uint32_t i = 0; images && i < image_count; i++) {
        uint32_t slot = image_index(images[i].image);
        h = hash_of(mix64(h, slot == UINT32_MAX || !g->images[slot].px ? 0u : g->images[slot].gen), &images[i], sizeof(ImageInst));
    }
    return h ? h : 1u;
}

// Marks the tiles of this part of what 'c' draws as changed, and notes the place for draw_spots. What belongs to a fading
// layer changes the layer's picture, which is drawn again whole (prepare_layers).
static void touch_part(UiGpu *g, const Cmd *c, int x0, int y0, int x1, int y1) {
    if (c->layer) {
        Layer *l = &g->layers[c->layer - 1];
        l->hash = mix64(l->hash, g->moves);
        return;
    }
    x0 = maxi(x0, c->x0); y0 = maxi(y0, c->y0); x1 = mini(x1, c->x1); y1 = mini(y1, c->y1);
    if (x0 >= x1 || y0 >= y1) return;
    if (g->spot_n < MAX_SPOTS) g->spots[g->spot_n] = (Spot){ x0, y0, x1, y1 };
    g->spot_n++;
    for (int ty = y0 / TILE; ty <= (y1 - 1) / TILE; ty++)
        for (int tx = x0 / TILE; tx <= (x1 - 1) / TILE; tx++) {
            uint64_t *t = &g->want[(uint32_t)ty * g->cols + (uint32_t)tx];
            *t = mix64(*t, g->moves);
        }
}
static void touch(UiGpu *g, const Cmd *c) { touch_part(g, c, c->x0, c->y0, c->x1, c->y1); }

// A straight line that shows another part of itself changes only between where each of its ends was and is: a song's
// progress by a pixel, where it would be drawn again all along. Whatever lies between the ends showed and still does;
// so does what lies outside them, or didn't and still doesn't. Lines that fade toward an end change all along.
static void touch_line(UiGpu *g, const Cmd *c, const StrokeInst *was, const StrokeInst *now) {
    if (!straight(now) || (float)now->arc[2] > 0.01f || was->arc[2] != now->arc[2] || was->arc[3] != now->arc[3]) { touch(g, c); return; }
    for (int end = 0; end < 2; end++) {
        if (was->arc[end] == now->arc[end]) continue;
        int x0, y0, x1, y1;
        line_part(g, now, (float)was->arc[end], (float)now->arc[end], &x0, &y0, &x1, &y1);
        touch_part(g, c, x0, y0, x1, y1);
    }
}

// The drawing threads take the places side by side, so no two may share a pixel: those that do become one.
static void join_spots(UiGpu *g) {
    for (uint32_t i = 0; i < g->spot_n; i++)
        for (uint32_t j = i + 1; j < g->spot_n;) {
            Spot *a = &g->spots[i], *b = &g->spots[j];
            if (a->x0 >= b->x1 || b->x0 >= a->x1 || a->y0 >= b->y1 || b->y0 >= a->y1) { j++; continue; }
            *a = (Spot){ mini(a->x0, b->x0), mini(a->y0, b->y0), maxi(a->x1, b->x1), maxi(a->y1, b->y1) };
            *b = g->spots[--g->spot_n];
            // The larger one can reach one that was passed.
            i = 0; j = 1;
        }
}

// Whether 'b' holds the last frame wherever touch noted a place, none of them under a fading layer: then draw_spots can
// draw only those places. Asked before g->listed takes this frame's tiles.
static bool spots_fit(UiGpu *g, const SoftBuf *b) {
    if (!g->spot_n || g->spot_n > MAX_SPOTS) return false;
    join_spots(g);
    for (uint32_t i = 0; i < g->spot_n; i++) {
        const Spot *s = &g->spots[i];
        for (int ty = s->y0 / TILE; ty <= (s->y1 - 1) / TILE; ty++)
            for (int tx = s->x0 / TILE; tx <= (s->x1 - 1) / TILE; tx++) {
                size_t t = (size_t)ty * g->cols + (size_t)tx;
                if (b->hash[t] != g->listed[t] || tile_layered(g, (uint32_t)ty, (uint32_t)tx)) return false;
            }
    }
    return true;
}

// Draws again only the places touch noted instead of the whole tiles they lie on: the level meter's bars are a few
// pixels wide in a tile of a thousand. Each of those tiles then counts as drawn. Pixels come out the same whatever
// rectangle is asked for, so the picture is the same as each_changed's.
static uint32_t draw_spots(UiGpu *g, SoftBuf *b) {
    for (uint32_t i = 0; i < g->spot_n; i++) {
        const Spot *s = &g->spots[i];
        raster_rect(g, b->px, s->x0, s->y0, s->x1, s->y1);
    }
    for (uint32_t i = 0; i < g->spot_n; i++) {
        const Spot *s = &g->spots[i];
        for (int ty = s->y0 / TILE; ty <= (s->y1 - 1) / TILE; ty++)
            for (int tx = s->x0 / TILE; tx <= (s->x1 - 1) / TILE; tx++) {
                size_t t = (size_t)ty * g->cols + (size_t)tx;
                b->hash[t] = g->want[t];
            }
    }
    return g->spot_n;
}

// Gives the boxes that pulse in the last frame's list the strength they have in 'quads', which is the same for all of them.
static void boxes_pulsed(UiGpu *g, const QuadInst *quads, uint32_t quad_count) {
    uint32_t i = 0;
    while (i < quad_count && !(quads[i].flags & UI_FLAG_PULSE)) i++;
    if (i == quad_count) return;
    float level = (float)quads[i].border[3];
    g->moves++;
    for (uint32_t k = 0; k < g->cmd_n; k++) {
        const Cmd *c = &g->cmds[k];
        if (c->type != C_QUAD) continue;
        QuadInst *q = &g->quads[c->ix];
        if (!(q->flags & UI_FLAG_PULSE) || (float)q->border[3] == level) continue;
        QuadInst now = *q;
        now.border[3] = (_Float16)level;
        for (int n = 0; n < 3; n++) now.fill[n] = (_Float16)((float)q->shadow[n] + ((float)q->second_ink[n] - (float)q->shadow[n]) * level);
        // Most steps near either end come to the same color. The box stays as it was drawn then, edges and all.
        if ((float)q->fill[3] >= 0.9995f && solid(v4(now.fill)) == solid(v4(q->fill))) continue;
        *q = now;
        touch(g, c);
    }
}

// Whether these are the last frame's lines, each one the same but for the part of itself it shows: the level meter's
// do that 30 times a second. Such lines are taken over where they are in the list, and the tiles they lie on are
// marked as changed, so that only those are drawn again and the rest of the frame is not gone through.
static bool lines_moved(UiGpu *g, const StrokeInst *strokes, uint32_t stroke_count, uint32_t clip_count) {
    if (!room((void **)&g->lines, &g->line_cap, stroke_count, sizeof(StrokeInst))) return false;
    uint32_t base = 0, over = 0, base_max = 0, over_max = 0;
    ui_partition_strokes_banded(strokes, stroke_count, clip_count, g->lines, g->line_cap, &base, &base_max, NULL, &over, &over_max, NULL);
    if (base != g->line_base || over != g->line_over) return false;
    size_t arc = offsetof(StrokeInst, arc), after = arc + sizeof(strokes->arc);
    for (uint32_t i = 0; i < base + over; i++) {
        const uint8_t *now = (const uint8_t *)&g->lines[i], *was = (const uint8_t *)&g->strokes[i];
        if (memcmp(now, was, arc) != 0 || memcmp(now + after, was + after, sizeof(StrokeInst) - after) != 0) return false;
    }
    g->moves++;
    for (uint32_t i = 0; i < base + over; i++) {
        if (memcmp(&g->lines[i].arc, &g->strokes[i].arc, sizeof(strokes->arc)) == 0) continue;
        StrokeInst was = g->strokes[i];
        g->strokes[i].arc = g->lines[i].arc;
        for (uint32_t k = 0; k < g->cmd_n; k++) {
            const Cmd *c = &g->cmds[k];
            if (c->type != C_STROKE || c->ix != i) continue;
            touch_line(g, c, &was, &g->strokes[i]);
            break;
        }
    }
    return true;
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
    if (!g) return 0;
    uint32_t ic_prefix = g->icon_run_prefix;
    g->icon_run_prefix = 0u;
    if (ic_prefix > run_count) ic_prefix = run_count;
    if (!configure_targets(g)) return 0;
    if (!quads) quad_count = 0u;
    if (!tris) tri_count = 0u;
    if (!strokes) stroke_count = 0u;
    bool sidebar = isfinite(sidebar_w_pt) && sidebar_w_pt > 0.0f;
    if (!room((void **)&g->quads, &g->quad_cap, (uint64_t)quad_count + 1u, sizeof(QuadInst)) ||
        !room((void **)&g->tris, &g->tri_cap, tri_count, sizeof(TriInst)) ||
        !room((void **)&g->strokes, &g->stroke_cap, stroke_count, sizeof(StrokeInst))) return 0;
    uint64_t t0 = now_ns();
    size_t tiles = (size_t)g->rows * g->cols;
    uint32_t held_clips = clips ? (clip_count < MAX_CLIPS ? clip_count : MAX_CLIPS) : 0u;
    uint64_t sig = scene_sig(g, tris, tri_count, quads, quad_count, runs, run_count, text_bytes, text_len, images, image_count, clips, clip_count, ic_prefix, sidebar_w_pt);
    // The tiles as listed, without the layers mixed into them: prepare_layers mixes them in again.
    g->spot_n = 0u;
    if (sig == g->sig) memcpy(g->want, g->listed, tiles * 8u);
    bool moved = sig == g->sig && lines_moved(g, strokes, stroke_count, held_clips);
    // Until the list is whole again, there is none to go by.
    g->sig = 0u;
    if (moved) { boxes_pulsed(g, quads, quad_count); goto listed; }
    bool fresh = ui_text_begin_frame(g->text);
    if (fresh) g->atlas_gen++;

    uint32_t base_mask[UI_BAND_MASK_WORDS] = { 0 }, ov_mask[UI_BAND_MASK_WORDS] = { 0 }, bm[UI_BAND_MASK_WORDS], om[UI_BAND_MASK_WORDS];
    uint32_t base_max = 0u, ov_max = 0u, b_max, o_max, qn = 0u;
#define JOIN() do { ui_band_mask_or(base_mask, bm); ui_band_mask_or(ov_mask, om); if (b_max > base_max) base_max = b_max; if (o_max > ov_max) ov_max = o_max; } while (0)
    if (sidebar) {
        QuadInst bg;
        memset(&bg, 0, sizeof(bg));
        bg.rect = (blood_f32x4){ 0.0f, 0.0f, sidebar_w_pt, (float)g->height_pt };
        bg.fill = (blood_f16x4){ (_Float16)srgb_to_lin(24), (_Float16)srgb_to_lin(24), (_Float16)srgb_to_lin(26), (_Float16)1.0f };
        g->quads[qn++] = bg;
        ui_band_mask_set(base_mask, 0u);
    }
    uint32_t fb_cn = clips ? (clip_count < MAX_CLIPS ? clip_count : MAX_CLIPS) : 0u;
    if (fb_cn) memcpy(g->clips, clips, (size_t)fb_cn * sizeof(ClipRect));
    uint32_t bq = 0, oq = 0, bi = 0, oi = 0, bs = 0, os = 0, bt = 0, ot = 0;
    ui_partition_quads_banded(quads, quad_count, fb_cn, g->quads + qn, g->quad_cap - qn, &bq, &b_max, bm, &oq, &o_max, om); JOIN();
    bq += qn;
    ui_partition_images_banded(images, image_count, fb_cn, g->imgs, MAX_IMAGE_INSTS, &bi, &b_max, bm, &oi, &o_max, om); JOIN();
    ui_partition_strokes_banded(strokes, stroke_count, fb_cn, g->strokes, g->stroke_cap, &bs, &b_max, bm, &os, &o_max, om); JOIN();
    g->line_base = bs; g->line_over = os;
    ui_partition_tris_banded(tris, tri_count, fb_cn, g->tris, g->tri_cap, &bt, &b_max, bm, &ot, &o_max, om); JOIN();
    g->s_src = g->strokes;

    uint32_t bigm[UI_BAND_MASK_WORDS] = { 0 }, oigm[UI_BAND_MASK_WORDS] = { 0 }, bgm[UI_BAND_MASK_WORDS] = { 0 }, ogm[UI_BAND_MASK_WORDS] = { 0 };
    if (runs && text_bytes) {
        for (uint32_t i = 0u; i < run_count; i++) {
            uint32_t b = ui_run_band(&runs[i]);
            bool ic = i < ic_prefix;
            if (runs[i].align & UI_RUN_OVERLAY) { ui_band_mask_set(ic ? oigm : ogm, b); if (b > ov_max) ov_max = b; }
            else { ui_band_mask_set(ic ? bigm : bgm, b); if (b > base_max) base_max = b; }
        }
        ui_band_mask_or(base_mask, bigm); ui_band_mask_or(base_mask, bgm);
        ui_band_mask_or(ov_mask, oigm); ui_band_mask_or(ov_mask, ogm);
    }
    uint32_t bf[UI_MAX_DRAW_BAND + 1u], bc[UI_MAX_DRAW_BAND + 1u], of[UI_MAX_DRAW_BAND + 1u], oc[UI_MAX_DRAW_BAND + 1u];
    uint32_t bif[UI_MAX_DRAW_BAND + 1u], bic[UI_MAX_DRAW_BAND + 1u], oif[UI_MAX_DRAW_BAND + 1u], oic[UI_MAX_DRAW_BAND + 1u];
    const TextRun *mine = runs ? runs + ic_prefix : NULL;
    uint32_t mine_n = run_count - ic_prefix, cn, bg, og, big, oig;
    // A full glyph sheet starts over, and the whole frame is shaped again.
    do {
        cn = fb_cn;
        bg = shape_layer_glyphs(g->text, mine, mine_n, text_bytes, text_len, false, g->glyphs, 0u, g->clips, &cn, fb_cn, base_max, bgm, bf, bc);
        og = shape_layer_glyphs(g->text, mine, mine_n, text_bytes, text_len, true, g->glyphs, bg, g->clips, &cn, fb_cn, ov_max, ogm, of, oc);
        big = oig = 0u;
        if (ic_prefix && runs) {
            big = shape_layer_glyphs(g->text, runs, ic_prefix, text_bytes, text_len, false, g->glyphs, bg + og, g->clips, &cn, fb_cn, base_max, bigm, bif, bic);
            oig = shape_layer_glyphs(g->text, runs, ic_prefix, text_bytes, text_len, true, g->glyphs, bg + og + big, g->clips, &cn, fb_cn, ov_max, oigm, oif, oic);
        }
        if (fresh) break;
        fresh = ui_text_begin_frame(g->text);
        if (fresh) g->atlas_gen++;
    } while (fresh);
    uint32_t dy0, dy1;
    (void)ui_text_take_dirty(g->text, &dy0, &dy1);
    g->cn = cn;

    g->cmd_n = g->layer_n = 0u;
    for (size_t i = 0; i < tiles; i++) g->want[i] = 0x2545F4914F6CDD1DuLL;
    push_layer(g, 0u, bq, 0u, bt, 0u, bi, 0u, bs, bg + og, big, 0u, bg, base_max, base_mask, bigm, ic_prefix ? bif : NULL, bic, bgm, bf, bc);
    push_layer(g, bq, oq, bt, ot, bi, oi, bs, os, bg + og + big, oig, bg, og, ov_max, ov_mask, oigm, ic_prefix ? oif : NULL, oic, ogm, of, oc);

listed:
    g->sig = sig;
    SoftBuf *last = &g->bufs[g->front], *b = take_buf(g);
    if (!b) { g->sig = 0u; return 0; }
    // The desktop may be reading the last picture, and so may this.
    if (!last->used || last->w != b->w || last->h != b->h) last = b;
    uint64_t t1 = now_ns();
    bool spots = moved && spots_fit(g, b);
    memcpy(g->listed, g->want, tiles * 8u);
    prepare_layers(g);
    par_begin(g);
    g->rolled = roll_frame(g, b->px, b->hash, &b->roll, last->px, &last->roll, moved);
    uint32_t changed = spots ? draw_spots(g, b) : 0u;
    changed += g->rolled ? 1u : each_changed(g, b->hash, g->layer_n ? layered_rect : raster_rect, b->px);
    par_end(g, b->px);
    if (soft_check()) check_frame(g, b->px);
    memcpy(b->hash, g->want, tiles * 8u);
    uint64_t t2 = now_ns();
    uint32_t differ = 0;
    for (size_t t = 0; t < tiles; t++) differ += g->want[t] != g->shown[t];
    if (g->kind == UI_SURFACE_WAYLAND) {
        wl_surface_attach(g->surf, b->wl, 0, 0);
        changed += each_changed(g, g->shown, damage_rect, b);
        wl_surface_commit(g->surf);
        b->busy = true;
        wl_display_flush(g->dpy);
    } else if (g->kind == UI_SURFACE_XCB) {
        changed += each_changed(g, g->shown, damage_rect, b);
        xcb_flush(g->xc);
    }
    memcpy(g->shown, g->want, tiles * 8u);
    if (soft_trace()) fprintf(stderr, "frame: list %5.2f ms, draw %5.2f ms, send %5.2f ms, %u items, %u tiles%s\n", (double)(t1 - t0) / 1e6, (double)(t2 - t1) / 1e6, (double)(now_ns() - t2) / 1e6, g->cmd_n, differ, spots ? ", in spots" : moved ? ", moved" : "");
    uint64_t us = (now_ns() - t0) / 1000uLL;
    // A frame the same as the last is no sign of life: an app may send those for as long as it runs. Nor is one that
    // changes only a little of the window (SMALL_PART), unless the window had put its picture away.
    if (changed && ((size_t)differ * SMALL_PART >= tiles || g->away)) {
        g->drawn_ns = t0;
        g->resting = false;
#if UI_LINUX_HAS_TEXT
        // Seen again, and its frame is on the way: the 7 ms Fontconfig takes to load pass unnoticed now, and would
        // not in the frame that first shows a letter of another script.
        if (g->away && ui_fonts_begin()) ui_fonts_end();
#endif
        g->away = false;
    }
    return us ? us : 1uLL;
}

uint64_t ui_gpu_read_pixels(UiGpu *g, uint8_t *dst, uint64_t cap) {
    if (!g || !dst || !g->bufs[g->front].used) return 0;
    const SoftBuf *b = &g->bufs[g->front];
    if (cap < b->size) return 0;
    memcpy(dst, b->px, b->size);
    return b->size;
}

bool ui_gpu_save_png(UiGpu *g, const char *path) {
    if (!g || !path || !g->bufs[g->front].used) return false;
    const SoftBuf *b = &g->bufs[g->front];
    uint8_t *px = malloc(b->size);
    if (!px) return false;
    for (size_t i = 0; i < b->size / 4u; i++) {
        uint32_t p = b->px[i], a = p >> 24;
        uint8_t *o = px + i * 4u, bgr[3] = { (uint8_t)(p >> 16), (uint8_t)(p >> 8), (uint8_t)p };
        for (int k = 0; k < 3; k++) o[k] = a == 255u ? bgr[k] : a ? lin_to_srgb_u8(dec8[bgr[k]] * 255.0f / (float)a) : 0u;
        o[3] = (uint8_t)a;
    }
    bool ok = write_png(path, px, b->w, b->h);
    free(px);
    return ok;
}
