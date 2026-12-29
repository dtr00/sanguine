// Processor-only renderer for ui on Windows: ../soft_raster.inc draws into memory of the window's own, and GDI copies what
// changed into the picture the desktop keeps of the window. No graphics driver, and none of Direct3D, is loaded for it.
#include "ui_win.h"
#if UI_WIN_SOFT
#include <windows.h>
#include <dwmapi.h>
#include <malloc.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include "../ui_clips.h"
#include "pages_win.h"
#include "threads_win.h"
// Words of Windows' own headers, from when memory was near or far.
#undef near
#undef far
#undef NEAR

// malloc aligns to 16 bytes here, and what aligned_alloc gave could not be handed to free.
#define aligned_alloc(align, size) malloc(size)

// Clang has these two called for 16-bit numbers, and Microsoft's libraries don't have them.
__attribute__((weak)) float __extendhfsf2(_Float16 half) {
    uint16_t h;
    memcpy(&h, &half, sizeof(h));
    uint32_t sign = (uint32_t)(h & 0x8000u) << 16, exp = h >> 10 & 31u, mant = h & 1023u, bits;
    if (exp == 31u) bits = sign | 0x7F800000u | mant << 13;
    else if (exp) bits = sign | (exp + 112u) << 23 | mant << 13;
    else if (!mant) bits = sign;
    else {
        int up = __builtin_clz(mant) - 21;
        bits = sign | (uint32_t)(113 - up) << 23 | (mant << up & 1023u) << 13;
    }
    float f;
    memcpy(&f, &bits, sizeof(f));
    return f;
}
__attribute__((weak)) _Float16 __truncsfhf2(float f) {
    uint16_t h = ui_f32_to_f16_bits(f);
    _Float16 out;
    memcpy(&out, &h, sizeof(out));
    return out;
}

// What this host keeps besides (soft_types.inc).
typedef struct {
    HWND   hwnd;       // NULL when nothing is shown
    HANDLE frame;      // rings when the desktop shows its next picture, while the window animates
    bool   frame_set;
} SoftHost;
#include "../soft_types.inc"

static uint64_t now_ns(void) {
    static LARGE_INTEGER freq;
    LARGE_INTEGER now;
    if (!freq.QuadPart) (void)QueryPerformanceFrequency(&freq);
    (void)QueryPerformanceCounter(&now);
    uint64_t t = (uint64_t)now.QuadPart, f = (uint64_t)freq.QuadPart;
    return t / f * 1000000000uLL + t % f * 1000000000uLL / f;
}

#include "../soft_raster.inc"

static void drop_buf(SoftBuf *b) {
    ui_pages_free(b->px, b->size);
    free(b->hash);
    drop_roll(&b->roll);
    memset(b, 0, sizeof(*b));
}

// GDI has copied a picture by the time it answers, so one is enough.
static SoftBuf *take_buf(UiGpu *g) {
    SoftBuf *b = &g->bufs[g->front];
    if (b->used && (b->w != g->px_w || b->h != g->px_h)) drop_buf(b);
    if (b->used) return b;
    size_t size = (size_t)g->px_w * g->px_h * 4u;
    b->hash = calloc((size_t)g->rows * g->cols, sizeof(uint64_t));
    b->px = ui_pages_new(size, false);
    if (!b->hash || !b->px) { drop_buf(b); return NULL; }
    b->size = size; b->w = g->px_w; b->h = g->px_h; b->used = true;
    return b;
}

typedef struct { HDC dc; const SoftBuf *b; } Showing;
static void show_rect(UiGpu *g, void *ctx, int x0, int y0, int x1, int y1) {
    (void)g;
    const Showing *s = ctx;
    int h = y1 - y0;
    // The rows alone, from the top one down: which row GDI starts at in a part of a picture depends on its direction.
    BITMAPINFO bi = { .bmiHeader = { .biSize = sizeof(BITMAPINFOHEADER), .biWidth = (LONG)s->b->w, .biHeight = -h, .biPlanes = 1, .biBitCount = 32, .biCompression = BI_RGB } };
    (void)SetDIBitsToDevice(s->dc, x0, y0, (DWORD)(x1 - x0), (DWORD)h, x0, 0, 0, (UINT)h, s->b->px + (size_t)y0 * s->b->w, &bi, DIB_RGB_COLORS);
}
static uint32_t show_buf(UiGpu *g, SoftBuf *b) {
    if (!g->os.hwnd) return 0;
    Showing s = { GetDC(g->os.hwnd), b };
    if (!s.dc) return 0;
    uint32_t changed = each_changed(g, g->shown, show_rect, &s);
    (void)GdiFlush();
    (void)ReleaseDC(g->os.hwnd, s.dc);
    return changed;
}

static void host_rest(UiGpu *g) { ui_text_rest(g->text); }
static void host_rest_unseen(void) {}
static void host_give_back(void) { (void)HeapCompact(GetProcessHeap(), 0); }
static void seen_again(void) {}

// text_win.c takes the band before the glyphs.
#define ui_text_shape_band(t, runs, rn, bytes, len, over, out, start, cap, clips, cn, cc, fc, band) \
    ui_text_shape_band(t, runs, rn, bytes, len, over, (uint32_t)(band), out, start, cap, clips, cn, cc, fc)
#include "../linux/draw_shared.inc"
#include "../soft_scene.inc"

UiGpu *ui_gpu_create(const UiWinSurface *surf, uint32_t width_pt, uint32_t height_pt, float scale) {
    UiGpu *g = calloc(1, sizeof(*g));
    if (!g) return NULL;
    make_tables();
    g->os.hwnd = surf && surf->kind != UI_WIN_SURFACE_HEADLESS ? (HWND)surf->hwnd : NULL;
    g->max_dim = SOFT_MAX_DIM;
    g->width_pt = width_pt ? width_pt : 1u; g->height_pt = height_pt ? height_pt : 1u;
    g->scale = isfinite(scale) && scale >= 0.25f ? scale : 1.0f;
    g->drawn_ns = now_ns();
    g->glyphs = ui_pages_new(MAX_GLYPHS * sizeof(GlyphInst), true);
    g->clips = ui_pages_new(MAX_CLIPS * sizeof(ClipRect), true);
    g->imgs = calloc(MAX_IMAGE_INSTS, sizeof(ImageInst));
    g->text = ui_text_create(g->scale);
    if (!g->glyphs || !g->clips || !g->imgs || !g->text || !ui_gpu_resize(g, width_pt, height_pt, scale)) {
        fprintf(stderr, "ui: could not build the renderer\n");
        ui_gpu_destroy(g);
        return NULL;
    }
    return g;
}

void ui_gpu_destroy(UiGpu *g) {
    if (!g) return;
    par_rest();
    ui_text_destroy(g->text);
    for (int i = 0; i < MAX_BUFS; i++) drop_buf(&g->bufs[i]);
    for (uint32_t i = 0; i < MAX_IMAGES + UI_MAX_EXTERNAL; i++) drop_image(&g->images[i]);
    if (g->os.frame) (void)CloseHandle(g->os.frame);
    free(g->quads); free(g->tris); free(g->strokes); free(g->imgs);
    ui_pages_free(g->glyphs, 0); ui_pages_free(g->clips, 0);
    free(g->cmds); free(g->want); free(g->shown); free(g->listed);
    drop_layers(g);
    drop_roll(&g->roll_spare);
    free(g->lines);
    free(g);
}

bool ui_gpu_resize(UiGpu *g, uint32_t width_pt, uint32_t height_pt, float scale) {
    if (!g) return false;
    if (width_pt) g->width_pt = width_pt;
    if (height_pt) g->height_pt = height_pt;
    if (isfinite(scale) && scale >= 0.25f && scale != g->scale) { g->scale = scale; ui_text_set_scale(g->text, scale); }
    // The picture is exactly the window's pixels: a window is seldom whole points when it is zoomed or the screen is scaled.
    RECT rc;
    if (g->os.hwnd && GetClientRect(g->os.hwnd, &rc) && rc.right > 0 && rc.bottom > 0) { g->fit_w = (uint32_t)rc.right; g->fit_h = (uint32_t)rc.bottom; }
    return configure_targets(g);
}

uint64_t ui_gpu_render(
    UiGpu *g,
    const QuadInst *quads, uint32_t quad_count,
    const TriInst *tris, uint32_t tri_count,
    const TextRun *runs, uint32_t run_count,
    const uint8_t *text_bytes, uint64_t text_len,
    const StrokeInst *strokes, uint32_t stroke_count,
    const ImageInst *images, uint32_t image_count,
    const ClipRect *clips, uint32_t clip_count,
    float sidebar_w_pt,
    uint64_t flags
) {
    return render_scene(g, tris, tri_count, quads, quad_count, runs, run_count, text_bytes, text_len, strokes, stroke_count, images, image_count, clips, clip_count, sidebar_w_pt, !(flags & UI_PRESENT_OFFSCREEN));
}

// Windows asks for the window's picture again, as when it was made larger: the last one, for as long as it fits.
void ui_gpu_paint(UiGpu *g, void *dc, int x0, int y0, int x1, int y1) {
    const SoftBuf *b = g ? &g->bufs[g->front] : NULL;
    if (!b || !b->used) return;
    x0 = maxi(x0, 0); y0 = maxi(y0, 0); x1 = mini(x1, (int)b->w); y1 = mini(y1, (int)b->h);
    if (x0 < x1 && y0 < y1) show_rect(g, &(Showing){ (HDC)dc, b }, x0, y0, x1, y1);
}
// Whether there is a picture to show again without drawing one.
bool ui_gpu_has_picture(const UiGpu *g) { return g && g->bufs[g->front].used; }

bool ui_gpu_register_face(UiGpu *g, uint32_t face, const uint8_t *spec, uint64_t spec_len, uint32_t weight) {
    return g && ui_text_register_face(g->text, face, spec, spec_len, weight);
}

uint64_t ui_gpu_read_pixels(UiGpu *g, uint8_t *dst, uint64_t cap) {
    if (!g) return 0;
    if (!dst || !cap) return (uint64_t)g->px_w << 32 | g->px_h;
    const SoftBuf *b = &g->bufs[g->front];
    if (!b->used || cap < b->size) return 0;
    memcpy(dst, b->px, b->size);
    return b->size;
}

// While the window animates, each frame is made as the desktop begins on its next picture. Windows' own waits are up to
// 16 ms late, and this timer is not.
void *ui_gpu_frame_latency_handle(UiGpu *g) {
    if (!g || !g->os.hwnd) return NULL;
    if (!g->os.frame) g->os.frame = CreateWaitableTimerExW(NULL, NULL, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS);
    if (!g->os.frame) return NULL;
    if (g->os.frame_set) return g->os.frame;
    LARGE_INTEGER freq, now;
    (void)QueryPerformanceFrequency(&freq);
    (void)QueryPerformanceCounter(&now);
    int64_t period = freq.QuadPart / 60, left;
    DWM_TIMING_INFO ti = { .cbSize = sizeof(ti) };
    if (SUCCEEDED(DwmGetCompositionTimingInfo(NULL, &ti)) && ti.qpcRefreshPeriod > 0) {
        period = (int64_t)ti.qpcRefreshPeriod;
        left = period - (now.QuadPart - (int64_t)ti.qpcVBlank) % period;
        if (left > period) left -= period;
    } else left = period;
    // Never two for one picture: what is left of this one may be next to nothing.
    if (left < period / 4) left += period;
    LARGE_INTEGER due = { .QuadPart = -(left * 10000000 / freq.QuadPart) };
    if (!SetWaitableTimer(g->os.frame, &due, 0, NULL, NULL, FALSE)) return NULL;
    g->os.frame_set = true;
    return g->os.frame;
}
void ui_gpu_note_frame_latency_ready(UiGpu *g) { if (g) g->os.frame_set = false; }

// What only a graphics card has.
uint64_t ui_gpu_pending_fence(UiGpu *g, uint64_t token) { (void)g; (void)token; return 0; }
bool     ui_gpu_upload_external_pixels(UiGpu *g, uint32_t slot, const uint8_t *px, uint64_t len, uint32_t w, uint32_t h, uint32_t row, uint32_t order) {
    (void)g; (void)slot; (void)px; (void)len; (void)w; (void)h; (void)row; (void)order;
    return false;
}
bool     ui_gpu_clear_external_texture(UiGpu *g, uint32_t slot) { (void)g; (void)slot; return false; }
uint64_t ui_gpu_debug_error_count(const UiGpu *g) { (void)g; return 0; }
#endif
