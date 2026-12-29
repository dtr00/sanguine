// The drawing itself, in plain C with no operating system in it: quads, triangles, pictures,
// strokes and letters by the same maths as linux/shaders.wgsl.inc, blended in linear light (lines
// aside, see `blend_line`) onto BGRA sRGB pixels, and the tile fingerprints that say which parts of
// a frame changed. A host defines UiGpu, SoftImage, Cmd and InkLut, includes this, and shows the
// pixels its own way (linux/soft_linux.inc, win/soft_win.c).

static float   dec8[256];
static uint8_t enc16[65536];

static float srgb_f(float s) { return s <= 0.04045f ? s / 12.92f : powf((s + 0.055f) / 1.055f, 2.4f); }
static float srgb_to_lin(uint8_t c) { return srgb_f((float)c / 255.0f); }
static uint8_t lin_to_srgb_u8(float c) {
    if (!(c > 0.0f)) return 0u;
    if (c >= 1.0f) return 255u;
    float s = c <= 0.0031308f ? c * 12.92f : 1.055f * powf(c, 1.0f / 2.4f) - 0.055f;
    return !(s > 0.0f) ? 0u : (s >= 1.0f ? 255u : (uint8_t)roundf(s * 255.0f));
}
static void make_tables(void) {
    if (enc16[65535]) return;
    for (int i = 0; i < 256; i++) dec8[i] = srgb_to_lin((uint8_t)i);
    int at = 0;
    for (int k = 0; k < 256; k++) {
        int end = k == 255 ? 65536 : (int)ceilf(srgb_f(((float)k + 0.5f) / 255.0f) * 65535.0f);
        for (; at < end; at++) enc16[at] = (uint8_t)k;
    }
}

static inline float clamp01(float v) { return v < 0.0f ? 0.0f : (v > 1.0f ? 1.0f : v); }
static inline float maxf(float a, float b) { return a > b ? a : b; }
static inline float minf(float a, float b) { return a < b ? a : b; }
static inline int   maxi(int a, int b) { return a > b ? a : b; }
static inline int   mini(int a, int b) { return a < b ? a : b; }
static inline float mixf(float a, float b, float t) { return a * (1.0f - t) + b * t; }
static inline float smooth(float a, float b, float v) { float t = clamp01((v - a) / (b - a)); return t * t * (3.0f - 2.0f * t); }
static inline float len2(float x, float y) { return sqrtf(x * x + y * y); }
static inline V4 v4(blood_f16x4 h) { return (V4){ (float)h[0], (float)h[1], (float)h[2], (float)h[3] }; }
static inline uint32_t enc1(float c) { int i = (int)(c * 65535.0f + 0.5f); return enc16[i < 0 ? 0 : (i > 65535 ? 65535 : i)]; }

// Premultiplied linear colour (r, g, b, a) over the sRGB pixel, as the sRGB render target blends.
static inline void blend(uint32_t *p, V4 c) {
    uint32_t d = *p;
    float k = 1.0f - c[3];
    float a = c[3] + (float)(d >> 24) * (k / 255.0f);
    *p = enc1(c[2] + dec8[d & 255u] * k) | enc1(c[1] + dec8[(d >> 8) & 255u] * k) << 8
       | enc1(c[0] + dec8[(d >> 16) & 255u] * k) << 16 | (uint32_t)(minf(a, 1.0f) * 255.0f + 0.5f) << 24;
}
// The colour `ink` (sRGB bytes) covering part `a` of the pixel, mixed the way a browser mixes the edge of
// a line. In linear light a thin light line on dark looks thicker than the same dark line on light.
static inline void blend_line(uint32_t *p, const float ink[3], float a) {
    uint32_t d = *p, out = (uint32_t)(minf(a + (float)(d >> 24) * ((1.0f - a) / 255.0f), 1.0f) * 255.0f + 0.5f) << 24;
    for (int i = 0; i < 3; i++) {
        uint32_t shift = 16u - 8u * (uint32_t)i;
        out |= (uint32_t)(mixf((float)((d >> shift) & 255u), ink[i], a) + 0.5f) << shift;
    }
    *p = out;
}
static inline uint32_t solid(V4 c) {
    return enc1(c[2]) | enc1(c[1]) << 8 | enc1(c[0]) << 16 | (uint32_t)(clamp01(c[3]) * 255.0f + 0.5f) << 24;
}

// ---- clips ----
static float clip_cov(const ClipRect *cr, float px, float py, float aa) {
    blood_f32x4 c = cr->rect;
    if (c[0] == 0.0f && c[1] == 0.0f && c[2] == 0.0f && c[3] == 0.0f) return 1.0f;
    float x0 = c[0], y0 = c[1], x1 = c[0] + c[2], y1 = c[1] + c[3];
    if (!(c[2] > 0.0f && c[3] > 0.0f && c[2] < 1e9f && c[3] < 1e9f) || !(px >= x0 && px <= x1 && py >= y0 && py <= y1)) return 0.0f;
    float r[4], mr = 0.0f;
    for (int i = 0; i < 4; i++) { float v = cr->radii[i]; r[i] = v > 0.01f && v < 1e9f ? v : 0.0f; mr = maxf(mr, r[i]); }
    if (mr <= 0.01f) return 1.0f;
    float qx = maxf(x0 - px, px - x1), qy = maxf(y0 - py, py - y1);
    float d = len2(maxf(qx, 0.0f), maxf(qy, 0.0f)) + minf(maxf(qx, qy), 0.0f);
    if (r[0] > 0 && px < x0 + r[0] && py < y0 + r[0]) d = maxf(d, len2(px - x0 - r[0], py - y0 - r[0]) - r[0]);
    if (r[1] > 0 && px > x1 - r[1] && py < y0 + r[1]) d = maxf(d, len2(px - x1 + r[1], py - y0 - r[1]) - r[1]);
    if (r[2] > 0 && px > x1 - r[2] && py > y1 - r[2]) d = maxf(d, len2(px - x1 + r[2], py - y1 + r[2]) - r[2]);
    if (r[3] > 0 && px < x0 + r[3] && py > y1 - r[3]) d = maxf(d, len2(px - x0 - r[3], py - y1 + r[3]) - r[3]);
    return clamp01(0.5f - d / (2.0f * aa));
}

// Pixels whose centre lies in [a, b] points: [first, end).
static inline int first_px(float a, float pt) { return (int)ceilf(minf(maxf(a / pt - 0.5f, -1e6f), 1e6f)); }
static inline int end_px(float b, float pt) { return (int)floorf(minf(maxf(b / pt - 0.5f, -1e6f), 1e6f)) + 1; }

// The clip an instance carries: a slot in the table, or its own plain rectangle. `even` when its four corners are
// one quarter circle each, none reaching into another.
typedef struct { ClipRect r; bool none, hidden, round, even; float mr; } Clip;
static Clip clip_slot(const UiGpu *g, uint32_t slot, bool bad_hides) {
    Clip c = { .none = true };
    if (slot >= g->cn && slot >= MAX_CLIPS) { c.hidden = bad_hides; return c; }
    c.r = g->clips[slot];
    blood_f32x4 q = c.r.rect;
    if (q[0] == 0.0f && q[1] == 0.0f && q[2] == 0.0f && q[3] == 0.0f) return c;
    c.none = false;
    if (!(q[2] > 0.0f && q[3] > 0.0f && q[2] < 1e9f && q[3] < 1e9f)) { c.hidden = true; return c; }
    for (int i = 0; i < 4; i++) { float v = c.r.radii[i]; if (v > 0.01f && v < 1e9f) c.mr = maxf(c.mr, v); }
    c.round = c.mr > 0.01f;
    c.even = c.round && c.r.radii[0] == c.mr && c.r.radii[1] == c.mr && c.r.radii[2] == c.mr && c.r.radii[3] == c.mr && c.mr * 2.0f <= minf(q[2], q[3]);
    return c;
}
static Clip clip_own(blood_f32x4 q) {
    Clip c = { .r = { .rect = q } };
    c.none = q[0] == 0.0f && q[1] == 0.0f && q[2] == 0.0f && q[3] == 0.0f;
    c.hidden = !c.none && (!(q[2] > 0.0f) || !(q[3] > 0.0f));
    return c;
}
static Clip clip_inst(const UiGpu *g, uint32_t flags, blood_f32x4 own) {
    return (flags & 32u) ? clip_slot(g, flags >> 16, true) : clip_own(own);
}
// Narrows a pixel box to the clip; every pixel left is inside its rectangle.
static bool clip_box(const UiGpu *g, const Clip *c, int *x0, int *y0, int *x1, int *y1) {
    if (c->hidden) return false;
    if (!c->none) {
        blood_f32x4 q = c->r.rect;
        *x0 = maxi(*x0, first_px(q[0], g->ptx)); *x1 = mini(*x1, end_px(q[0] + q[2], g->ptx));
        *y0 = maxi(*y0, first_px(q[1], g->pty)); *y1 = mini(*y1, end_px(q[1] + q[3], g->pty));
    }
    return *x0 < *x1 && *y0 < *y1;
}
// In a row `ed` from the nearer of the edges above and below it, how far in from a side the pixels start that a corner
// of radius `r` leaves whole: those at least `keep` inside its curve. Below zero when the row has none. Such a pixel is
// covered in full, so it comes out the same drawn the short way as worked out one by one.
static inline float corner_inset(float r, float ed, float keep) {
    float dy = maxf(r - ed, 0.0f), rin = r - keep;
    return rin > dy ? r - sqrtf(rin * rin - dy * dy) : -1.0f;
}
// The part of a row [x0, x1) the clip covers fully, inside a box clip_box already narrowed. With `curved`, a row its
// corners cut into keeps what lies inside their curves, and without, only what lies between them.
static void clip_full_of(const UiGpu *g, const Clip *c, float py, int *x0, int *x1, bool curved) {
    if (!c->round) return;
    blood_f32x4 q = c->r.rect;
    float half = 0.5f * g->ptx, ed = minf(py - q[1], q[1] + q[3] - py);
    if (ed < half * 0.999f) { *x1 = *x0; return; }
    float in = ed < c->mr + half ? c->mr + half : half * 0.999f;
    if (curved && c->even && ed < c->mr + half) {
        float whole = corner_inset(c->mr, ed, 0.5f / g->scale + 0.01f * g->ptx);
        if (whole >= 0.0f && whole < in) in = whole;
    }
    int end = *x1;
    *x0 = mini(maxi(*x0, first_px(q[0] + in, g->ptx)), end);
    *x1 = maxi(mini(end, end_px(q[0] + q[2] - in, g->ptx)), *x0);
}
static void clip_full(const UiGpu *g, const Clip *c, float py, int *x0, int *x1) { clip_full_of(g, c, py, x0, x1, true); }

// ---- quads ----
static float poly_erf(float x) {
    float a = fabsf(x), t = 1.0f / (1.0f + 0.3275911f * a);
    float y = 1.0f - (((((1.061405429f * t - 1.453152027f) * t) + 1.421413741f) * t - 0.284496736f) * t + 0.254829592f) * t * expf(-a * a);
    return x < 0.0f ? -y : (x > 0.0f ? y : 0.0f);
}
static float shadow_box(float px, float py, float hx, float hy, float r, float sigma, bool sharp) {
    float s = maxf(sigma * 0.5f, 0.5f), inv = 1.0f / (1.41421356f * s), ax = fabsf(px), ay = fabsf(py);
    if (sharp) {
        float gx = 0.5f * (poly_erf((hx - ax) * inv) + poly_erf((hx + ax) * inv));
        float gy = 0.5f * (poly_erf((hy - ay) * inv) + poly_erf((hy + ay) * inv));
        return clamp01(gx * gy);
    }
    float rad = minf(maxf(r, 0.0f), minf(hx, hy)), qx = ax - (hx - rad), qy = ay - (hy - rad);
    float d = len2(maxf(qx, 0.0f), maxf(qy, 0.0f)) + minf(maxf(qx, qy), 0.0f) - rad;
    float base = 0.5f * (1.0f - poly_erf(d * inv));
    float w = 0.0f;
    if (qx > 0.0f && qy > 0.0f) w = 1.0f;
    else if (qy > 0.0f) w = clamp01(0.5f + qx * (0.5f / s));
    else if (qx > 0.0f) w = clamp01(0.5f + qy * (0.5f / s));
    if (w <= 0.0f) return clamp01(base);
    float delta = 3.0f * s * s / (2.0f * maxf(rad, 1e-3f));
    float arc = 0.6666667f * base + 0.3333333f * (0.5f * (1.0f - poly_erf((d + delta) * inv)));
    return clamp01(mixf(base, arc, w));
}
// A soft shadow costs an exponential or two for every pixel, and a box fading in over its own needs all of
// them each frame. So one quarter of each is kept, worked out where it is looked at: the other three mirror it.
// `v` is one more than the shadow, of 65534, and 0 where it isn't known yet.
typedef struct { float hx, hy, r, sigma, ptx, pty, ox, oy; int w, h; uint16_t *v; uint64_t used; } ShadowMap;
#define SHADOW_MAPS    6
#define SHADOW_MAP_CAP (1u << 19)
static ShadowMap shadow_maps[SHADOW_MAPS];
static uint64_t  shadow_clock;

// The kept shadow of a box whose middle is `cx`, `cy` pixels in, or NULL when it can't be mirrored there.
static ShadowMap *shadow_map(float cx, float cy, float hx, float hy, float r, float sigma, float ptx, float pty) {
    float dx = cx * 2.0f, dy = cy * 2.0f;
    if (fabsf(dx - roundf(dx)) > 0.002f || fabsf(dy - roundf(dy)) > 0.002f) return NULL;
    // How far the first pixel's middle is from the box's.
    float ox = ((int)roundf(dx) & 1) ? 0.0f : 0.5f, oy = ((int)roundf(dy) & 1) ? 0.0f : 0.5f;
    ShadowMap *m = &shadow_maps[0];
    for (int i = 0; i < SHADOW_MAPS; i++) {
        ShadowMap *k = &shadow_maps[i];
        if (k->v && k->hx == hx && k->hy == hy && k->r == r && k->sigma == sigma && k->ptx == ptx && k->pty == pty && k->ox == ox && k->oy == oy) {
            k->used = ++shadow_clock;
            return k;
        }
        if (k->used < m->used) m = k;
    }
    float w = (hx + sigma * 2.4f + 2.0f) / ptx + 2.0f, h = (hy + sigma * 2.4f + 2.0f) / pty + 2.0f;
    if (!(w * h <= (float)SHADOW_MAP_CAP)) return NULL;
    free(m->v);
    *m = (ShadowMap){ hx, hy, r, sigma, ptx, pty, ox, oy, (int)w, (int)h, calloc((size_t)w * (size_t)h, sizeof(uint16_t)), ++shadow_clock };
    return m->v ? m : NULL;
}
static void forget_shadows(void) {
    for (int i = 0; i < SHADOW_MAPS; i++) { free(shadow_maps[i].v); shadow_maps[i] = (ShadowMap){ 0 }; }
}
// `px`, `py` from the middle of the shadow, in points.
static inline float shadow_at(ShadowMap *m, float px, float py) {
    int x = (int)(fabsf(px) / m->ptx - m->ox + 0.5f), y = (int)(fabsf(py) / m->pty - m->oy + 0.5f);
    if (x >= m->w || y >= m->h) return 0.0f;
    uint16_t *v = &m->v[(size_t)y * (size_t)m->w + (size_t)x];
    if (!*v) *v = (uint16_t)(shadow_box(((float)x + m->ox) * m->ptx, ((float)y + m->oy) * m->pty, m->hx, m->hy, m->r, m->sigma, false) * 65534.0f + 1.5f);
    return (float)(*v - 1) * (1.0f / 65534.0f);
}
static float sdf_rrect(float px, float py, float hx, float hy, float r, bool sq) {
    float mh = minf(hx, hy), rad = minf(r, mh), qx = fabsf(px) - (hx - rad), qy = fabsf(py) - (hy - rad);
    float ox = maxf(qx, 0.0f), oy = maxf(qy, 0.0f), outer;
    if (sq && rad > 1.5f && rad < mh * 0.95f && ox > 0.0f && oy > 0.0f) {
        float e = mixf(2.7f, 2.0f, smooth(0.55f, 0.95f, rad / maxf(mh, 1e-4f)));
        outer = powf(powf(ox / rad, e) + powf(oy / rad, e), 1.0f / e) * rad;
    } else outer = len2(ox, oy);
    return outer + minf(maxf(qx, qy), 0.0f) - rad;
}
static inline float corner_r(float px, float py, V4 r) {
    float v = px > 0.0f ? (py > 0.0f ? r[2] : r[1]) : (py > 0.0f ? r[3] : r[0]);
    return maxf(v, 0.0f);
}
static float shadow_r(float px, float py, V4 r, float sigma) {
    float s = maxf(sigma * 0.5f, 0.5f), tx = smooth(-s, s, px), ty = smooth(-s, s, py);
    return mixf(mixf(maxf(r[0], 0), maxf(r[1], 0), tx), mixf(maxf(r[3], 0), maxf(r[2], 0), tx), ty);
}
static inline float fract(float v) { return v - floorf(v); }
// `fract` of what is not below zero, which needs no rounding down.
static inline float fract_up(float v) { return v - (float)(int)v; }
static inline float ign(int x, int y) {
    return (fract_up(52.9829189f * fract_up(((float)x + 0.5f) * 0.06711056f + ((float)y + 0.5f) * 0.00583715f)) - 0.5f) / 255.0f;
}
static V4 dither_slope(V4 c) {
    float ia = 1.0f / maxf(c[3], 1e-6f);
    V4 s = { 0 };
    for (int i = 0; i < 3; i++)
        s[i] = minf(maxf(2.27488f * powf(maxf(c[i] * ia, 0.0031308f), 7.0f / 12.0f), 1.0f / 12.92f), 1.0f) * c[3];
    return s;
}
// The same for black, which most of a shadow is.
#define DITHER_BLACK 0.0787f
static inline V4 dithered(V4 c, V4 slope, float n) {
    return (V4){ maxf(c[0] + n * slope[0], 0), maxf(c[1] + n * slope[1], 0), maxf(c[2] + n * slope[2], 0), c[3] };
}

typedef struct {
    blood_f32x4 rect;
    V4 fill, ink, border, shadow, radii;
    float hx, hy, mr, aa, bw;
    uint32_t kind, flags;
    bool has_shadow, has_border;
    ShadowMap *map;
} Quad;

static Quad quad_of(const UiGpu *g, const QuadInst *q) {
    Quad o = { .rect = q->rect, .fill = v4(q->fill), .ink = v4(q->second_ink), .border = v4(q->border),
               .shadow = v4(q->shadow), .radii = v4(q->radii), .kind = q->kind, .flags = q->flags };
    o.hx = q->rect[2] * 0.5f; o.hy = q->rect[3] * 0.5f;
    o.mr = maxf(maxf(o.radii[0], o.radii[1]), maxf(o.radii[2], o.radii[3]));
    o.aa = 0.5f / g->scale;
    o.has_shadow = q->kind == 0u && o.shadow[0] > 0.01f && o.shadow[3] > 0.001f;
    o.has_border = q->kind == 0u && o.border[0] > 0.01f && o.ink[3] > 0.001f;
    o.bw = o.has_border ? o.border[0] : 0.0f;
    if (o.has_shadow && o.mr > 0.01f && o.radii[0] == o.mr && o.radii[1] == o.mr && o.radii[2] == o.mr && o.radii[3] == o.mr)
        o.map = shadow_map((o.rect[0] + o.hx) / g->ptx, (o.rect[1] + o.hy + o.shadow[1]) / g->pty, o.hx, o.hy, o.mr, o.shadow[0], g->ptx, g->pty);
    return o;
}

// quad_fs for one pixel, before the clip; false when it draws nothing.
static bool quad_px(const Quad *q, float ptx, float pty, int x, int y, V4 *out, bool *dith) {
    float px = ptx - (q->rect[0] + q->hx), py = pty - (q->rect[1] + q->hy), aa = q->aa;
    float d = sdf_rrect(px, py, q->hx, q->hy, corner_r(px, py, q->radii), (q->flags & 1u) != 0u);
    float cov = clamp01(0.5f - d / (2.0f * aa));
    if (q->mr <= 0.01f) cov = fabsf(px) <= q->hx && fabsf(py) <= q->hy ? 1.0f : 0.0f;
    *dith = false;
    (void)x; (void)y;
    if (q->kind == 1u) { *out = (V4){ 0, 0, 0, cov }; return cov > 0.0005f; }
    if (q->kind == 4u) {
        float ux = px / maxf(q->hx, 1e-4f), uy = py / maxf(q->hy, 1e-4f), d2 = ux * ux + uy * uy;
        if (d2 >= 1.0f) return false;
        float s = q->shadow[0] > 0.01f ? q->shadow[0] : 0.45f, k = 0.5f / (s * s), edge = expf(-k);
        *out = q->fill * (clamp01((expf(-k * d2) - edge) / maxf(1.0f - edge, 1e-5f)) * (1.0f - d2));
        *dith = true;
        return (*out)[3] > 0.0005f;
    }
    if (q->kind == 2u || q->kind == 3u) {
        if (cov <= 0.0005f) return false;
        V4 rim = q->border, lit = q->shadow, rk = q->ink;
        bool pill = q->kind == 3u;
        float kx = minf(maxf(q->mr * 1.25f, 12.0f), maxf(q->hx * 0.85f, 2.0f)), ky = minf(maxf(q->mr * 1.25f, 12.0f), maxf(q->hy * 0.85f, 2.0f));
        float nx = expf(-maxf(q->hx - px, 0) / kx) - expf(-maxf(q->hx + px, 0) / kx);
        float ny = expf(-maxf(q->hy - py, 0) / ky) - expf(-maxf(q->hy + py, 0) / ky);
        float il = 1.0f / sqrtf(nx * nx + ny * ny + 0.015f); nx *= il; ny *= il;
        float top = clamp01(-ny), bot = clamp01(ny), nl = 1.0f / len2(0.65f, 0.76f), dg = (nx * 0.65f + ny * 0.76f) * nl;
        float tl = powf(clamp01(-dg), 2.1f), br = powf(clamp01(dg), 2.4f);
        V4 hi = { 1, 1, 1, 0 };
        if (rk[3] > 0.0005f) {
            for (int i = 0; i < 3; i++) hi[i] = clamp01(rk[i] / maxf(rk[3], 0.0005f));
            hi /= maxf(maxf(hi[0], hi[1]), maxf(hi[2], 0.001f)); hi[3] = 0.0f;
        }
        V4 col = q->fill * cov;
        if (lit[2] > 0.0005f) {
            float sheen = expf(-clamp01((pty - q->rect[1]) / maxf(q->rect[3], 1.0f)) * 5.2f) * lit[2] * cov, a = clamp01(col[3] + sheen * 0.4f);
            col += hi * sheen; col[3] = a;
        }
        if (rim[2] > 0.0005f) {
            float fr = expf(-maxf(-d, 0.0f) / (maxf(rim[1], 1.0f) * 0.36f)) * cov;
            float w = pill ? 0.45f + 0.65f * top : 0.72f + 0.28f * top + 0.14f * bot + lit[1] * (0.25f * tl + 0.18f * br);
            float gl = fr * rim[2] * w;
            V4 gc = hi * gl; gc[3] = minf(maxf(gl * 0.82f, 0.0f), 0.88f);
            col = gc + col * (1.0f - gc[3]);
        }
        float ring = clamp01(cov - clamp01(0.5f - (d + maxf(rim[0], 0.5f)) / (2.0f * aa)));
        if (ring > 0.0005f && rk[3] > 0.0005f) {
            float w = pill ? 0.30f + 0.85f * top : 0.45f + 0.55f * top + 0.25f * bot + lit[0] * (0.35f * tl + 0.22f * br);
            V4 bc = rk * (ring * w);
            if (!(q->flags & 16u) && rim[3] > 0.0005f) {
                float pr = rim[3] * ring * (0.35f + 0.65f * (tl + br)) * 0.35f;
                bc += (V4){ clamp01(-nx), clamp01(fabsf(ny)) * 0.5f, clamp01(nx), 0 } * pr;
            }
            col = bc + col * (1.0f - clamp01(bc[3]));
        }
        *out = col; *dith = true;
        return col[3] > 0.0005f;
    }
    if (q->kind == 5u) {
        if (cov <= 0.0005f) return false;
        float t = q->shadow[0] > 0.5f ? clamp01((pty - q->rect[1]) / maxf(q->rect[3], 1.0f)) : clamp01((ptx - q->rect[0]) / maxf(q->rect[2], 1.0f));
        V4 gr = q->fill * (1.0f - t) + q->ink * t;
        float ra = 0.0f;
        if (q->border[0] > 0.01f && q->shadow[1] > 0.001f)
            ra = clamp01(q->shadow[1] * clamp01(cov - clamp01(0.5f - (d + q->border[0]) / (2.0f * aa))));
        *out = (V4){ ra, ra, ra, ra } + gr * maxf(cov - ra, 0.0f);
        *dith = true;
        return (*out)[3] > 0.0005f;
    }
    V4 o = { 0 }, bc = { 0 };
    if (q->has_border) bc = q->ink * clamp01(cov - clamp01(0.5f - (d + q->bw) / (2.0f * aa)));
    V4 qc = bc + q->fill * maxf(cov - bc[3], 0.0f);
    if (q->has_shadow && qc[3] < 1.0f) {
        float sy = py - q->shadow[1];
        o[3] = (q->map ? shadow_at(q->map, px, sy) : shadow_box(px, sy, q->hx, q->hy, shadow_r(px, sy, q->radii, q->shadow[0]), q->shadow[0], q->mr <= 0.01f)) * q->shadow[3];
        *dith = true;
    }
    *out = qc + o * (1.0f - clamp01(qc[3]));
    return (*out)[3] > 0.0005f;
}

static void quad_bounds(const UiGpu *g, const QuadInst *q, int *x0, int *y0, int *x1, int *y1) {
    blood_f32x4 r = q->rect;
    V4 sh = v4(q->shadow);
    // Past half a pixel an edge covers nothing, so only a shadow needs more room.
    float pad = q->kind == 0u && sh[0] > 0.01f && sh[3] > 0.001f ? sh[0] * 2.4f + fabsf(sh[1]) + 2.0f : 0.5f / g->scale;
    *x0 = first_px(r[0] - pad, g->ptx); *x1 = end_px(r[0] + r[2] + pad, g->ptx);
    *y0 = first_px(r[1] - pad, g->pty); *y1 = end_px(r[1] + r[3] + pad, g->pty);
}

static void quad_slow(const UiGpu *g, uint32_t *row, const Quad *q, const Clip *c, int y, int x0, int x1, bool full) {
    float py = ((float)y + 0.5f) * g->pty;
    for (int x = x0; x < x1; x++) {
        float px = ((float)x + 0.5f) * g->ptx;
        V4 col; bool dith;
        if (q->map && (fabsf(px - q->rect[0] - q->hx) > q->hx + 1.0f || fabsf(py - q->rect[1] - q->hy) > q->hy + 1.0f)) {
            // Past the box there is only its shadow.
            col = (V4){ 0, 0, 0, shadow_at(q->map, px - q->rect[0] - q->hx, py - q->rect[1] - q->hy - q->shadow[1]) * q->shadow[3] };
            if (col[3] <= 0.0005f) continue;
            dith = true;
        } else if (!quad_px(q, px, py, x, y, &col, &dith)) continue;
        if (!full) {
            float cc = clip_cov(&c->r, px, py, q->aa);
            if (cc <= 0.0005f) continue;
            col *= cc;
            if (col[3] <= 0.0005f) continue;
        }
        if (dith) {
            bool black = col[0] == 0.0f && col[1] == 0.0f && col[2] == 0.0f;
            float s = DITHER_BLACK * col[3];
            col = dithered(col, black ? (V4){ s, s, s, 0.0f } : dither_slope(col), ign(x, y));
        }
        blend(&row[x], col);
    }
}

// The middle of a see-through box over its own shadow, where neither edge nor border reaches.
#define VEIL_STEPS 64
static void veil_row(const UiGpu *g, uint32_t *row, const Quad *q, const V4 *slopes, int y, int x0, int x1) {
    float sy = ((float)y + 0.5f) * g->pty - (q->rect[1] + q->hy) - q->shadow[1], k = 1.0f - q->fill[3];
    for (int x = x0; x < x1; x++) {
        float s = shadow_at(q->map, ((float)x + 0.5f) * g->ptx - (q->rect[0] + q->hx), sy);
        V4 col = q->fill;
        col[3] += s * q->shadow[3] * k;
        blend(&row[x], dithered(col, slopes[(int)(s * (float)VEIL_STEPS + 0.5f)], ign(x, y)));
    }
}

static void draw_quad(UiGpu *g, uint32_t *fb, const QuadInst *qi, int x0, int y0, int x1, int y1) {
    Quad q = quad_of(g, qi);
    Clip c = clip_inst(g, qi->flags, qi->clip);
    if (!clip_box(g, &c, &x0, &y0, &x1, &y1)) return;
    bool flat = q.kind == 0u, ramp = q.kind == 5u, down = q.shadow[0] > 0.5f;
    if (flat && !q.has_shadow && !q.has_border && q.fill[3] <= 0.0005f) return;
    // A see-through box over its own shadow has no flat middle.
    bool veil = flat && q.has_shadow && q.fill[3] < 0.999f;
    V4 slopes[VEIL_STEPS + 1];
    if (veil) {
        flat = false;
        veil = q.map != NULL;
        for (int i = 0; veil && i <= VEIL_STEPS; i++) {
            V4 col = q.fill;
            col[3] += (float)i / (float)VEIL_STEPS * q.shadow[3] * (1.0f - q.fill[3]);
            slopes[i] = dither_slope(col);
        }
    }
    float edge = q.kind == 5u ? maxf(q.border[0], 0.0f) : q.bw;
    float in = q.mr <= 0.01f && !q.has_border && !(ramp && q.border[0] > 0.01f) ? 0.0f : edge + 0.5f * g->ptx * 0.999f;
    // A round corner leaves whole what lies inside its curve, not only what lies beside it: most of a circle. Not where
    // the short way dithers by a table or by another rule for black than the long way, which would show as other grain.
    bool black = q.fill[0] == 0.0f && q.fill[1] == 0.0f && q.fill[2] == 0.0f && q.ink[0] == 0.0f && q.ink[1] == 0.0f && q.ink[2] == 0.0f;
    bool curved = !veil && !(ramp && black);
    float rad = minf(q.mr, minf(q.hx, q.hy)), keep = edge + q.aa + 0.01f * g->ptx;
    bool even = curved && !(q.flags & 1u) && q.mr > 0.01f && q.radii[0] == q.mr && q.radii[1] == q.mr && q.radii[2] == q.mr && q.radii[3] == q.mr;
    uint32_t sol = solid(q.fill);
    bool opaque = q.fill[3] >= 0.9995f;
    uint8_t lut[4][256];
    bool have_lut = false;
    V4 *cols = NULL;
    for (int y = y0; y < y1; y++) {
        uint32_t *row = fb + (size_t)y * g->px_w;
        float py = ((float)y + 0.5f) * g->pty;
        // The bounds take in a row above and below, where a box without a shadow has nothing.
        if (!q.has_shadow && maxf(q.rect[1] - py, py - q.rect[1] - q.rect[3]) >= q.aa * 0.999f) continue;
        int fx0 = x0, fx1 = x1;
        clip_full_of(g, &c, py, &fx0, &fx1, curved);
        int ix0 = fx1, ix1 = fx1;
        if (flat || ramp || veil) {
            float ed = minf(py - q.rect[1], q.rect[1] + q.rect[3] - py);
            if (ed >= in) {
                float inx = q.mr > 0.01f && ed < q.mr + in ? q.mr + in : in;
                if (even && inx > in) {
                    float whole = corner_inset(rad, ed, keep);
                    if (whole >= 0.0f && whole < inx) inx = whole;
                }
                ix0 = maxi(fx0, first_px(q.rect[0] + inx, g->ptx));
                ix1 = mini(fx1, end_px(q.rect[0] + q.rect[2] - inx, g->ptx));
                if (ix1 <= ix0) ix0 = ix1 = fx1;
            }
        }
        if (ix1 <= ix0 && q.kind == 0u && !q.has_shadow) {
            // Along a straight edge, between the corners, every pixel is the same.
            float end = maxf(q.mr, q.bw) + 1.0f;
            int ex0 = maxi(fx0, first_px(q.rect[0] + end, g->ptx)), ex1 = mini(fx1, end_px(q.rect[0] + q.rect[2] - end, g->ptx));
            if (ex1 > ex0) {
                V4 col; bool dith;
                if (quad_px(&q, ((float)ex0 + 0.5f) * g->ptx, py, ex0, y, &col, &dith)) for (int x = ex0; x < ex1; x++) blend(&row[x], col);
                quad_slow(g, row, &q, &c, y, x0, fx0, false);
                quad_slow(g, row, &q, &c, y, fx0, ex0, true);
                quad_slow(g, row, &q, &c, y, ex1, fx1, true);
                quad_slow(g, row, &q, &c, y, fx1, x1, false);
                continue;
            }
        }
        quad_slow(g, row, &q, &c, y, x0, fx0, false);
        quad_slow(g, row, &q, &c, y, fx0, ix0, true);
        if (ix1 > ix0 && veil) {
            veil_row(g, row, &q, slopes, y, ix0, ix1);
        } else if (ix1 > ix0 && flat) {
            if (opaque) for (int x = ix0; x < ix1; x++) row[x] = sol;
            else if (q.fill[3] > 0.0005f) {
                if (!have_lut) {
                    float k = 1.0f - q.fill[3];
                    for (int i = 0; i < 256; i++) {
                        for (int ch = 0; ch < 3; ch++) lut[ch][i] = (uint8_t)enc1(q.fill[2 - ch] + dec8[i] * k);
                        lut[3][i] = (uint8_t)(minf(q.fill[3] + (float)i * (k / 255.0f), 1.0f) * 255.0f + 0.5f);
                    }
                    have_lut = true;
                }
                uint32_t last = ~row[ix0], val = 0;
                for (int x = ix0; x < ix1; x++) {
                    uint32_t p = row[x];
                    if (p != last) {
                        last = p;
                        val = lut[0][p & 255u] | (uint32_t)lut[1][(p >> 8) & 255u] << 8 | (uint32_t)lut[2][(p >> 16) & 255u] << 16 | (uint32_t)lut[3][p >> 24] << 24;
                    }
                    row[x] = val;
                }
            }
        } else if (ix1 > ix0) {
            V4 col = q.fill, sl = { 0 };
            if (down) {
                float t = clamp01((py - q.rect[1]) / maxf(q.rect[3], 1.0f));
                col = q.fill * (1.0f - t) + q.ink * t;
                sl = dither_slope(col);
            } else if (!cols && !(cols = aligned_alloc(16, (size_t)(x1 - x0) * 2u * sizeof(V4)))) return;
            else if (y == y0 || cols[0][3] != cols[0][3]) {}
            // One that hides what is under it takes nothing from there.
            if (down && col[3] == 1.0f) for (int x = ix0; x < ix1; x++) {
                float n = ign(x, y);
                row[x] = enc1(maxf(col[2] + n * sl[2], 0)) | enc1(maxf(col[1] + n * sl[1], 0)) << 8 | enc1(maxf(col[0] + n * sl[0], 0)) << 16 | 0xff000000u;
            }
            else for (int x = ix0; x < ix1; x++) {
                if (!down) {
                    float t = clamp01((((float)x + 0.5f) * g->ptx - q.rect[0]) / maxf(q.rect[2], 1.0f));
                    col = q.fill * (1.0f - t) + q.ink * t;
                    sl = dither_slope(col);
                }
                if (col[3] > 0.0005f) blend(&row[x], dithered(col, sl, ign(x, y)));
            }
        }
        quad_slow(g, row, &q, &c, y, ix1, fx1, true);
        quad_slow(g, row, &q, &c, y, fx1, x1, false);
    }
    free(cols);
}

// Vibrancy (kind 1): fades what is there toward clear.
static void draw_hole(UiGpu *g, uint32_t *fb, const QuadInst *qi, int x0, int y0, int x1, int y1) {
    Quad q = quad_of(g, qi);
    Clip c = clip_inst(g, qi->flags, qi->clip);
    if (!clip_box(g, &c, &x0, &y0, &x1, &y1)) return;
    for (int y = y0; y < y1; y++) for (int x = x0; x < x1; x++) {
        float px = ((float)x + 0.5f) * g->ptx, py = ((float)y + 0.5f) * g->pty;
        V4 col; bool dith;
        if (!quad_px(&q, px, py, x, y, &col, &dith)) continue;
        float k = 1.0f - col[3] * (c.round ? clip_cov(&c.r, px, py, q.aa) : 1.0f);
        uint32_t *o = &fb[(size_t)y * g->px_w + (size_t)x], d = *o;
        *o = enc1(dec8[d & 255u] * k) | enc1(dec8[(d >> 8) & 255u] * k) << 8 | enc1(dec8[(d >> 16) & 255u] * k) << 16 | (uint32_t)((float)(d >> 24) * k + 0.5f) << 24;
    }
}

// ---- images ----
static inline V4 texel(uint32_t p) {
    float a = (float)(p >> 24) * (1.0f / 255.0f);
    return (V4){ dec8[p & 255u], dec8[(p >> 8) & 255u], dec8[(p >> 16) & 255u], a };
}
// Pixel `x` of a row of a picture: four bytes, or three for an opaque one, kept without its alpha (SoftImage).
static inline V4 image_texel(const uint8_t *row, int x, bool opaque) {
    if (opaque) {
        const uint8_t *p = row + (size_t)x * 3u;
        return (V4){ dec8[p[0]], dec8[p[1]], dec8[p[2]], 255.0f * (1.0f / 255.0f) };
    }
    uint32_t p;
    memcpy(&p, row + (size_t)x * 4u, 4u);
    return texel(p);
}
static inline uint8_t byte_of(int v) { return (uint8_t)(v < 0 ? 0 : v > 255 ? 255 : v); }
// Writes an opaque picture's brightness and color apart, the color of each four pixels as one.
static void halve_image(uint8_t *px, const uint8_t *rgba, uint32_t w, uint32_t h) {
    uint8_t *tone = px + (size_t)w * h;
    for (uint32_t y = 0; y < h; y += 2u)
        for (uint32_t x = 0; x < w; x += 2u, tone += 2) {
            int r = 0, g = 0, b = 0;
            for (uint32_t k = 0; k < 4u; k++) {
                size_t at = (size_t)(y + k / 2u) * w + x + k % 2u;
                const uint8_t *p = rgba + at * 4u;
                px[at] = byte_of((19595 * p[0] + 38470 * p[1] + 7471 * p[2] + 32768) >> 16);
                r += p[0]; g += p[1]; b += p[2];
            }
            tone[0] = byte_of(((-11059 * r - 21709 * g + 32768 * b + (1 << 17)) >> 18) + 128);
            tone[1] = byte_of(((32768 * r - 27439 * g - 5329 * b + (1 << 17)) >> 18) + 128);
        }
}
// Pixels 'a' to 'b' of row 'r' of such a picture, three bytes each and counted from its start. Each takes its color from the
// four places nearest to it.
static void halved_row(uint8_t *out, const SoftImage *im, int r, int a, int b) {
    int w2 = (int)im->w / 2, h2 = (int)im->h / 2, near = r / 2, far = mini(maxi(near + (r & 1 ? 1 : -1), 0), h2 - 1);
    const uint8_t *row = im->px + (size_t)r * im->w, *tone = im->px + (size_t)im->w * im->h;
    const uint8_t *n = tone + (size_t)near * im->w, *f = tone + (size_t)far * im->w;
    for (int x = a; x <= b; x++) {
        int c = (x / 2) * 2, d = mini(maxi(x / 2 + (x & 1 ? 1 : -1), 0), w2 - 1) * 2, y = row[x] * 65536 + 32768;
        int cb = ((9 * n[c] + 3 * n[d] + 3 * f[c] + f[d] + 8) >> 4) - 128, cr = ((9 * n[c + 1] + 3 * n[d + 1] + 3 * f[c + 1] + f[d + 1] + 8) >> 4) - 128;
        out[x * 3] = byte_of((y + 91881 * cr) >> 16);
        out[x * 3 + 1] = byte_of((y - 22554 * cb - 46802 * cr) >> 16);
        out[x * 3 + 2] = byte_of((y + 116130 * cb) >> 16);
    }
}
static void image_bounds(const UiGpu *g, const ImageInst *m, int *x0, int *y0, int *x1, int *y1) {
    blood_f32x4 r = m->rect;
    *x0 = first_px(r[0], g->ptx); *y0 = first_px(r[1], g->pty);
    *x1 = first_px(r[0] + r[2], g->ptx); *y1 = first_px(r[1] + r[3], g->pty);
}
static uint32_t image_index(uint32_t id) {
    uint32_t slot = id & ~UI_IMAGE_EXTERNAL;
    if ((id & UI_IMAGE_EXTERNAL) && slot && slot <= UI_MAX_EXTERNAL) return MAX_IMAGES + slot - 1;
    return id && id <= MAX_IMAGES ? id - 1 : UINT32_MAX;
}
// Which two columns of a picture a column of the window lies between, and how far it is into the second.
typedef struct { int a, b; float t; } ImageCol;
#define IMAGE_COLS 192
// Row `r` of a picture, stretched to the window's columns. `opaque` is spelled out by draw_image, for one loop of each kind.
static inline __attribute__((always_inline)) void image_row(V4 *restrict out, const uint8_t *r, const ImageCol *col, int n, bool opaque) {
    for (int i = 0; i < n; i++) out[i] = image_texel(r, col[i].a, opaque) * (1.0f - col[i].t) + image_texel(r, col[i].b, opaque) * col[i].t;
}
// Fine grain, from -1 to 1 and mostly small, the same for a pixel however often it is drawn.
static inline float grain_at(int x, int y) {
    uint32_t h = (uint32_t)x * 0x9E3779B1u ^ (uint32_t)y * 0x85EBCA77u;
    h = (h ^ h >> 15) * 0x2C1B3C6Du;
    h = (h ^ h >> 13) * 0x297A2D39u;
    h ^= h >> 16;
    return ((float)(h & 0xffffu) - (float)(h >> 16)) * (1.0f / 65536.0f);
}
// A see-through picture whose pixels each cover at least this many of the window's both ways holds only soft light. Between two shades
// of it lie few others, which would each show as a flat ring, so it gets grain of one shade.
#define GRAIN_FROM 4.0f
static inline __attribute__((always_inline)) void draw_image_rows(
    UiGpu *g, uint32_t *fb, const ImageInst *m, const SoftImage *im, const Clip *c, int x0, int y0, int x1, int y1, bool opaque
) {
    V4 tint = v4(m->tint);
    bool plain = tint[0] == 1.0f && tint[1] == 1.0f && tint[2] == 1.0f && tint[3] == 1.0f, solid_img = plain && opaque;
    float aa = 0.5f / g->scale, W = (float)im->w, H = (float)im->h;
    size_t stride = (size_t)im->w * (opaque ? 3u : 4u);
    float du = (m->uv[2] - m->uv[0]) / m->rect[2] * W, dv = (m->uv[3] - m->uv[1]) / m->rect[3] * H;
    ImageCol col[IMAGE_COLS];
    for (int x = x0; x < x1; x++) {
        float px = ((float)x + 0.5f) * g->ptx, u = m->uv[0] * W + (px - m->rect[0]) * du - 0.5f, fx = floorf(u);
        col[x - x0] = (ImageCol){ mini(maxi((int)fx, 0), (int)im->w - 1), mini(maxi((int)fx + 1, 0), (int)im->w - 1), u - fx };
    }
    // Two rows of the picture, kept from one row of the window to the next: the lower is often the next one's upper.
    V4 kept[2][IMAGE_COLS], *up = kept[0], *low = kept[1];
    uint8_t whole[HALVED_MOST * 3u];
    #define ROW_OF(r) (im->halved ? (halved_row(whole, im, r, col[0].a, col[x1 - x0 - 1].b), whole) : im->px + (size_t)(r) * stride)
    int up_at = -1, low_at = -1;
    for (int y = y0; y < y1; y++) {
        uint32_t *row = fb + (size_t)y * g->px_w;
        float py = ((float)y + 0.5f) * g->pty, v = m->uv[1] * H + (py - m->rect[1]) * dv - 0.5f;
        float fy = floorf(v), ty = v - fy;
        int r0 = mini(maxi((int)fy, 0), (int)im->h - 1), r1 = mini(maxi((int)fy + 1, 0), (int)im->h - 1);
        if (r0 == low_at) { V4 *k = up; up = low; low = k; low_at = up_at; up_at = r0; }
        if (r0 != up_at) { image_row(up, ROW_OF(r0), col, x1 - x0, opaque); up_at = r0; }
        if (r1 != low_at) { image_row(low, ROW_OF(r1), col, x1 - x0, opaque); low_at = r1; }
        int fx0 = x0, fx1 = x1;
        clip_full(g, c, py, &fx0, &fx1);
        for (int x = x0; x < x1; x++) {
            V4 s = up[x - x0] * (1.0f - ty) + low[x - x0] * ty;
            bool full = x >= fx0 && x < fx1;
            if (solid_img && full) { row[x] = solid(s); continue; }
            float al = s[3];
            s *= al; s[3] = al;
            s *= tint;
            if (!full) s *= clip_cov(&c->r, ((float)x + 0.5f) * g->ptx, py, aa);
            if (s[3] > 0.0005f) blend(&row[x], s);
        }
    }
    #undef ROW_OF
}
// Row `r` of such a picture, stretched to the window's columns: its colors by their opacity, as the window has them.
static void light_row(V4 *restrict out, const uint8_t *r, const ImageCol *col, int n) {
    for (int i = 0; i < n; i++) {
        const uint8_t *p = r + (size_t)col[i].a * 4u, *q = r + (size_t)col[i].b * 4u;
        float a = (float)p[3] * (1.0f - col[i].t) * (1.0f / 255.0f), b = (float)q[3] * col[i].t * (1.0f / 255.0f);
        out[i] = (V4){ p[2], p[1], p[0], 1 } * a + (V4){ q[2], q[1], q[0], 1 } * b;
    }
}
// Columns 'x0' to 'x1' of one, mixed as a browser does. The grain is told from the picture's corner, so that it moves
// with it, and there is none where the picture is what it lies on.
static void draw_light(UiGpu *g, uint32_t *fb, const ImageInst *m, const SoftImage *im, const Clip *c, int x0, int y0, int x1, int y1) {
    typedef int I4 __attribute__((vector_size(16)));
    typedef uint8_t B4 __attribute__((vector_size(4)));
    float W = (float)im->w, H = (float)im->h, aa = 0.5f / g->scale, part = (float)m->tint[3];
    float du = (m->uv[2] - m->uv[0]) / m->rect[2] * W, dv = (m->uv[3] - m->uv[1]) / m->rect[3] * H;
    int gx = first_px(m->rect[0], g->ptx), gy = first_px(m->rect[1], g->pty), n = x1 - x0;
    ImageCol col[IMAGE_COLS];
    V4 kept[2][IMAGE_COLS], *up = kept[0], *low = kept[1];
    for (int x = 0; x < n; x++) {
        float u = m->uv[0] * W + (((float)(x0 + x) + 0.5f) * g->ptx - m->rect[0]) * du - 0.5f, fx = floorf(u);
        col[x] = (ImageCol){ mini(maxi((int)fx, 0), (int)im->w - 1), mini(maxi((int)fx + 1, 0), (int)im->w - 1), u - fx };
    }
    int up_at = -1, low_at = -1;
    for (int y = y0; y < y1; y++) {
        uint32_t *row = fb + (size_t)y * g->px_w + x0;
        float py = ((float)y + 0.5f) * g->pty, v = m->uv[1] * H + (py - m->rect[1]) * dv - 0.5f, fy = floorf(v), ty = v - fy;
        int r0 = mini(maxi((int)fy, 0), (int)im->h - 1), r1 = mini(maxi((int)fy + 1, 0), (int)im->h - 1);
        if (r0 == low_at) { V4 *k = up; up = low; low = k; low_at = up_at; up_at = r0; }
        if (r0 != up_at) { light_row(up, im->px + (size_t)r0 * im->w * 4u, col, n); up_at = r0; }
        if (r1 != low_at) { light_row(low, im->px + (size_t)r1 * im->w * 4u, col, n); low_at = r1; }
        int fx0 = x0, fx1 = x1;
        clip_full(g, c, py, &fx0, &fx1);
        for (int x = 0; x < n; x++) {
            V4 s = up[x] + (low[x] - up[x]) * ty;
            if (s[3] == 0.0f) continue;
            B4 p;
            memcpy(&p, &row[x], 4u);
            V4 was = __builtin_convertvector(p, V4), off = s - was * s[3];
            float far = maxf(fabsf(off[0]), maxf(fabsf(off[1]), fabsf(off[2]))), k = part;
            if (x0 + x < fx0 || x0 + x >= fx1) k *= clip_cov(&c->r, ((float)(x0 + x) + 0.5f) * g->ptx, py, aa);
            s = was + (off + grain_at(x0 + x - gx, y - gy) * minf(2.0f * far, 1.0f)) * k + 0.5f;
            I4 all = __builtin_convertvector(s, I4), over = all > 255;
            all = ((all & ~over) | (over & 255)) & ~(all >> 31);
            B4 now = __builtin_convertvector(all, B4);
            now[3] = p[3];
            memcpy(&row[x], &now, 4u);
        }
    }
}
static void draw_image(UiGpu *g, uint32_t *fb, const ImageInst *m, int x0, int y0, int x1, int y1) {
    uint32_t slot = image_index(m->image);
    if (slot == UINT32_MAX || !g->images[slot].px) return;
    const SoftImage *im = &g->images[slot];
    Clip c = clip_inst(g, m->flags, m->clip);
    if (!clip_box(g, &c, &x0, &y0, &x1, &y1)) return;
    bool light = !im->opaque && m->rect[2] >= GRAIN_FROM * g->ptx * (float)im->w && m->rect[3] >= GRAIN_FROM * g->pty * (float)im->h;
    for (; x0 < x1; x0 += IMAGE_COLS) {
        int e = mini(x0 + IMAGE_COLS, x1);
        if (light) draw_light(g, fb, m, im, &c, x0, y0, e, y1);
        else if (im->opaque) draw_image_rows(g, fb, m, im, &c, x0, y0, e, y1, true);
        else draw_image_rows(g, fb, m, im, &c, x0, y0, e, y1, false);
    }
}

// ---- triangles ----
static void tri_bounds(const UiGpu *g, const TriInst *t, int *x0, int *y0, int *x1, int *y1) {
    *x0 = first_px(minf(t->a[0], minf(t->b[0], t->c[0])), g->ptx); *x1 = end_px(maxf(t->a[0], maxf(t->b[0], t->c[0])), g->ptx);
    *y0 = first_px(minf(t->a[1], minf(t->b[1], t->c[1])), g->pty); *y1 = end_px(maxf(t->a[1], maxf(t->b[1], t->c[1])), g->pty);
}
static void draw_tri(UiGpu *g, uint32_t *fb, const TriInst *t, int x0, int y0, int x1, int y1) {
    uint32_t cs = t->meta[0];
    Clip c = cs == UI_NO_CLIP ? (Clip){ .none = true } : clip_slot(g, cs & 0xffffu, false);
    if (!clip_box(g, &c, &x0, &y0, &x1, &y1)) return;
    double ax = t->a[0], ay = t->a[1], bx = t->b[0], by = t->b[1], cx = t->c[0], cy = t->c[1];
    V4 ka = v4(t->ink_a), kb = v4(t->ink_b), kc = v4(t->ink_c);
    double area = (bx - ax) * (cy - ay) - (by - ay) * (cx - ax);
    if (area == 0.0) return;
    if (area < 0.0) { double q = bx; bx = cx; cx = q; q = by; by = cy; cy = q; V4 k = kb; kb = kc; kc = k; area = -area; }
    // A pixel on a shared edge belongs to the triangle whose top or left edge it is.
#define EDGE_IN(e, dx, dy) ((e) > 0.0 || ((e) == 0.0 && ((dy) < 0.0 || ((dy) == 0.0 && (dx) > 0.0))))
    for (int y = y0; y < y1; y++) for (int x = x0; x < x1; x++) {
        double px = ((double)x + 0.5) * g->ptx, py = ((double)y + 0.5) * g->pty;
        double e0 = (cx - bx) * (py - by) - (cy - by) * (px - bx), e1 = (ax - cx) * (py - cy) - (ay - cy) * (px - cx), e2 = (bx - ax) * (py - ay) - (by - ay) * (px - ax);
        if (!EDGE_IN(e0, cx - bx, cy - by) || !EDGE_IN(e1, ax - cx, ay - cy) || !EDGE_IN(e2, bx - ax, by - ay)) continue;
        V4 col = ka * (float)(e0 / area) + kb * (float)(e1 / area) + kc * (float)(e2 / area);
        if (c.round) col *= clip_cov(&c.r, (float)px, (float)py, 0.5f / g->scale);
        blend(&fb[(size_t)y * g->px_w + (size_t)x], col);
    }
}

// ---- strokes ----
static inline V2 bez(const StrokeInst *s, float t) {
    float m = 1.0f - t, a = m * m, b = 2.0f * m * t, c = t * t;
    return (V2){ a * s->ctrl[0] + b * s->ctrl[2] + c * s->end_w[0], a * s->ctrl[1] + b * s->ctrl[3] + c * s->end_w[1] };
}
static float bez_t(const StrokeInst *s, float px, float py) {
    float t = 0.5f, ax = s->ctrl[2] - s->ctrl[0], ay = s->ctrl[3] - s->ctrl[1], bx = s->end_w[0] - s->ctrl[2], by = s->end_w[1] - s->ctrl[3];
    for (int i = 0; i < 5; i++) {
        float m = 1.0f - t, dx = 2.0f * m * ax + 2.0f * t * bx, dy = 2.0f * m * ay + 2.0f * t * by;
        V2 p = bez(s, t);
        t = clamp01(t - ((p.x - px) * dx + (p.y - py) * dy) / (dx * dx + dy * dy + 1e-5f));
    }
    return t;
}
static float bez_int(float x, float d2, float eps) {
    float r = sqrtf(x * x + d2), lt = 0.0f;
    if (d2 > eps) lt = d2 * (x > 0 ? 1.0f : (x < 0 ? -1.0f : 0.0f)) * logf(maxf((fabsf(x) + r) / sqrtf(d2), 1.0f));
    return 0.5f * (x * r + lt);
}
static float bez_len(V2 a, V2 b, float t) {
    float c2 = a.x * a.x + a.y * a.y, a2 = b.x * b.x + b.y * b.y;
    if (a2 <= 1e-4f * c2) return t * len2(a.x + 0.5f * t * b.x, a.y + 0.5f * t * b.y);
    float sa = sqrtf(a2), u0 = (a.x * b.x + a.y * b.y) / sa, u1 = u0 + sa * t, d2 = maxf(c2 - u0 * u0, 0.0f), eps = 1e-10f * maxf(c2, a2);
    return maxf((bez_int(u1, d2, eps) - bez_int(u0, d2, eps)) / sa, 0.0f);
}
static float bez_t_for(V2 a, V2 b, float total, float sn) {
    if (sn <= 0.0f || sn >= 1.0f || total <= 1e-6f) return sn;
    float goal = sn * total, lo = 0.0f, hi = 1.0f, t = sn;
    for (int i = 0; i < 6; i++) {
        float err = bez_len(a, b, t) - goal;
        if (fabsf(err) <= 1e-5f * total) return t;
        if (err < 0.0f) lo = t; else hi = t;
        float spd = len2(a.x + t * b.x, a.y + t * b.y), mid = 0.5f * (lo + hi), cand = spd > 1e-5f ? t - err / spd : mid;
        t = cand > lo && cand < hi ? cand : mid;
    }
    return t;
}
static void stroke_bounds(const UiGpu *g, const StrokeInst *s, int *x0, int *y0, int *x1, int *y1) {
    float pad = s->end_w[2] + 1.0f, lx, ly, hx, hy;
    if (s->meta[3] == 2u) {
        float r = s->end_w[0] + pad;
        lx = s->ctrl[0] - r; hx = s->ctrl[0] + r; ly = s->ctrl[1] - r; hy = s->ctrl[1] + r;
    } else {
        lx = minf(s->ctrl[0], minf(s->ctrl[2], s->end_w[0])) - pad; hx = maxf(s->ctrl[0], maxf(s->ctrl[2], s->end_w[0])) + pad;
        ly = minf(s->ctrl[1], minf(s->ctrl[3], s->end_w[1])) - pad; hy = maxf(s->ctrl[1], maxf(s->ctrl[3], s->end_w[1])) + pad;
    }
    *x0 = first_px(lx, g->ptx); *x1 = end_px(hx, g->ptx); *y0 = first_px(ly, g->pty); *y1 = end_px(hy, g->pty);
}
// Whether a stroke is a straight line, whose middle point lies halfway between its ends. Its part from 0 to 1 is then
// told by where it lies on the line, not by its length as along a curve.
static bool straight(const StrokeInst *s) {
    if (s->meta[3] == 2u) return false;
    V2 ba = { s->ctrl[2] - s->ctrl[0], s->ctrl[3] - s->ctrl[1] }, bb = { s->ctrl[0] - 2.0f * s->ctrl[2] + s->end_w[0], s->ctrl[1] - 2.0f * s->ctrl[3] + s->end_w[1] };
    return bb.x * bb.x + bb.y * bb.y <= 1e-4f * (ba.x * ba.x + ba.y * ba.y);
}
// The pixels that the part of a straight line between t0 and t1 can reach, its round ends and soft edges included: the
// box around that part of the curve, which lies between its two ends and the point where their tangents meet, as far
// out as the line is thick.
static void line_part(const UiGpu *g, const StrokeInst *s, float t0, float t1, int *x0, int *y0, int *x1, int *y1) {
    float lo = minf(t0, t1), hi = maxf(t0, t1), pad = s->end_w[2] + 0.75f / g->scale + 0.5f;
    V2 a = bez(s, lo), b = bez(s, hi), ba = { s->ctrl[2] - s->ctrl[0], s->ctrl[3] - s->ctrl[1] };
    V2 bb = { s->ctrl[0] - 2.0f * s->ctrl[2] + s->end_w[0], s->ctrl[1] - 2.0f * s->ctrl[3] + s->end_w[1] };
    V2 m = { a.x + (hi - lo) * (ba.x + lo * bb.x), a.y + (hi - lo) * (ba.y + lo * bb.y) };
    *x0 = first_px(minf(a.x, minf(b.x, m.x)) - pad, g->ptx); *x1 = end_px(maxf(a.x, maxf(b.x, m.x)) + pad, g->ptx);
    *y0 = first_px(minf(a.y, minf(b.y, m.y)) - pad, g->pty); *y1 = end_px(maxf(a.y, maxf(b.y, m.y)) + pad, g->pty);
}
static void draw_stroke(UiGpu *g, uint32_t *fb, const StrokeInst *s, int x0, int y0, int x1, int y1) {
    // Of a straight line that shows only a part of itself, as a song's progress does, only that part is gone through.
    if (straight(s) && ((float)s->arc[0] > 0.0f || (float)s->arc[1] < 1.0f)) {
        int a, b, d, e;
        line_part(g, s, (float)s->arc[0], (float)s->arc[1], &a, &b, &d, &e);
        x0 = maxi(x0, a); y0 = maxi(y0, b); x1 = mini(x1, d); y1 = mini(y1, e);
        if (x0 >= x1 || y0 >= y1) return;
    }
    Clip c = s->meta[0] == UI_NO_CLIP ? (Clip){ .none = true } : clip_slot(g, s->meta[0], false);
    if (!clip_box(g, &c, &x0, &y0, &x1, &y1)) return;
    V4 arc = v4(s->arc), ink = v4(s->ink);
    float full = maxf(ink[3], 1e-6f), flat[3];
    for (int i = 0; i < 3; i++) flat[i] = (float)lin_to_srgb_u8(ink[i] / full);
    float hw = s->end_w[2], len = s->end_w[3], aa = 0.75f / g->scale, caa = 0.5f / g->scale;
    float s0 = arc[0], s1 = arc[1], feather = arc[2], period = arc[3], a0 = s->ctrl[2], sweep = s->ctrl[3] - a0;
    bool dashed = (s->meta[2] & 16u) && period > 0.01f, is_arc = s->meta[3] == 2u, caps = s->meta[2] & 1u;
    V2 ba = { s->ctrl[2] - s->ctrl[0], s->ctrl[3] - s->ctrl[1] }, bb = { s->ctrl[0] - 2.0f * s->ctrl[2] + s->end_w[0], s->ctrl[1] - 2.0f * s->ctrl[3] + s->end_w[1] };
    float total = 0.0f;
    bool by_len = false, line = !is_arc && bb.x * bb.x + bb.y * bb.y <= 1e-4f * (ba.x * ba.x + ba.y * ba.y);
    if (!is_arc && !line && (s0 > 0.0f || s1 < 1.0f || feather > 0.01f || dashed)) { total = bez_len(ba, bb, 1.0f); by_len = total > 1e-6f; }
    V2 e0 = { 0 }, e1 = { 0 };
    if (caps) {
        if (is_arc) {
            e0 = (V2){ s->ctrl[0] + s->end_w[0] * cosf(a0 + sweep * s0), s->ctrl[1] + s->end_w[0] * sinf(a0 + sweep * s0) };
            e1 = (V2){ s->ctrl[0] + s->end_w[0] * cosf(a0 + sweep * s1), s->ctrl[1] + s->end_w[0] * sinf(a0 + sweep * s1) };
        } else {
            e0 = bez(s, by_len ? bez_t_for(ba, bb, total, s0) : s0);
            e1 = bez(s, by_len ? bez_t_for(ba, bb, total, s1) : s1);
        }
    }
    // The whole curve lies between its ends' line and a parallel one through its third point: a pixel farther from
    // that band than the line is thick has nothing of it, and its nearest place on the curve needn't be looked for.
    float nx = s->ctrl[1] - s->end_w[1], ny = s->end_w[0] - s->ctrl[0], nl = len2(nx, ny), band0 = 0.0f, band1 = 0.0f;
    bool banded = !is_arc && nl > 1e-3f;
    if (banded) {
        nx /= nl; ny /= nl;
        float mid = ba.x * nx + ba.y * ny, reach = hw + aa + 0.01f;
        band0 = minf(mid, 0.0f) - reach; band1 = maxf(mid, 0.0f) + reach;
    }
    for (int y = y0; y < y1; y++) for (int x = x0; x < x1; x++) {
        float px = ((float)x + 0.5f) * g->ptx, py = ((float)y + 0.5f) * g->pty, d, t;
        if (banded) {
            float off = (px - s->ctrl[0]) * nx + (py - s->ctrl[1]) * ny;
            if (off < band0 || off > band1) continue;
        }
        if (is_arc) {
            float vx = px - s->ctrl[0], vy = py - s->ctrl[1];
            d = fabsf(len2(vx, vy) - s->end_w[0]);
            if (!caps && d > hw + aa) continue;
            float ang = vx * vx + vy * vy >= 1e-12f ? atan2f(vy, vx) : a0, rel = fmodf(ang - a0, 6.2831853f);
            if (sweep >= 0.0f) { if (rel < 0.0f) rel += 6.2831853f; } else if (rel > 0.0f) rel -= 6.2831853f;
            t = sweep == 0.0f ? 0.0f : rel / sweep;
        } else {
            t = bez_t(s, px, py);
            V2 b = bez(s, t);
            d = len2(px - b.x, py - b.y);
            // Farther from the whole curve than any part of the line reaches.
            if (!caps && d > hw + aa) continue;
        }
        float raw = t, d0 = 0.0f, d1 = 0.0f, cd = 0.0f;
        if (caps) {
            d0 = len2(px - e0.x, py - e0.y); d1 = len2(px - e1.x, py - e1.y); cd = minf(d0, d1);
            if (d > hw + aa && cd > hw + aa) continue;
        }
        if (by_len) t = raw <= 0.0f ? 0.0f : (raw >= 1.0f ? 1.0f : clamp01(bez_len(ba, bb, raw) / total));
        if (caps) {
            if (t < s0 || t > s1) {
                if (cd > hw + aa) continue;
                d = cd; t = d0 <= d1 ? s0 : s1;
            } else d = minf(d, cd);
        } else {
            if (t < s0 || t > s1) continue;
            if (!is_arc) {
                if (s0 <= 0.0f && raw <= 0.0f) {
                    V2 tg = ba;
                    if (tg.x * tg.x + tg.y * tg.y < 1e-8f) tg = (V2){ s->end_w[0] - s->ctrl[0], s->end_w[1] - s->ctrl[1] };
                    if ((px - s->ctrl[0]) * tg.x + (py - s->ctrl[1]) * tg.y < 0.0f) continue;
                }
                if (s1 >= 1.0f && raw >= 1.0f) {
                    V2 tg = { s->end_w[0] - s->ctrl[2], s->end_w[1] - s->ctrl[3] };
                    if (tg.x * tg.x + tg.y * tg.y < 1e-8f) tg = (V2){ s->end_w[0] - s->ctrl[0], s->end_w[1] - s->ctrl[1] };
                    if ((px - s->end_w[0]) * tg.x + (py - s->end_w[1]) * tg.y > 0.0f) continue;
                }
            }
        }
        float cov = clamp01((hw + 0.5f * aa - d) / maxf(aa, 1e-4f));
        if (cov <= 0.002f) continue;
        if (c.round) cov *= clip_cov(&c.r, px, py, caa);
        if (cov <= 0.002f) continue;
        float fade = 1.0f;
        if (feather > 0.01f) { fade = clamp01((t - s0) * maxf(len * g->scale, 1e-3f) / feather); fade *= fade; }
        if (dashed && fract(t * len / period) > (float)s->meta[1] / 255.0f) continue;
        V4 col = ink * (cov * fade);
        if (col[3] <= 0.0005f) continue;
        uint32_t *at = &fb[(size_t)y * g->px_w + (size_t)x];
        if (feather > 0.01f) blend(at, dithered(col, dither_slope(col), ign(x, y)));
        else blend_line(at, flat, col[3]);
    }
}

// ---- glyphs ----
static float enc_f(float l) { return l <= 0.0031308f ? l * 12.92f : 1.055f * powf(maxf(l, 0.0031308f), 1.0f / 2.4f) - 0.055f; }
static float text_cov1(float a, float il, float is, float bs) {
    float bl = srgb_f(bs), den = il - bl;
    if (fabsf(den) < 0.02f) return a;
    return clamp01((srgb_f(mixf(bs, is, a)) - bl) / den);
}
// Coverage after the light-on-dark or dark-on-light correction, for each of the 256 glyph levels. Each thread that
// draws keeps its own: they follow from the colour alone.
static _Thread_local InkLut ink_luts[16];
static _Thread_local uint32_t ink_lut_next;
static const float *ink_lut(const GlyphInst *gi, V4 col) {
    uint64_t key; memcpy(&key, &gi->color, 8);
    uint32_t pol = gi->clip_ix >> 30;
    for (int i = 0; i < 16; i++) if (ink_luts[i].set && ink_luts[i].key == key && ink_luts[i].pol == pol) return ink_luts[i].t;
    InkLut *l = &ink_luts[ink_lut_next++ & 15u];
    float al = maxf(col[3], 1e-6f), il = clamp01((col[0] * 0.2126f + col[1] * 0.7152f + col[2] * 0.0722f) / al), is = enc_f(il);
    float t = smooth(0.35f, 0.65f, is);
    l->key = key; l->pol = pol; l->set = true;
    for (int i = 0; i < 256; i++) {
        float a = (float)i / 255.0f;
        l->t[i] = a <= 0.002f ? 0.0f : pol == 1u ? text_cov1(a, il, is, 0.94f) : pol == 2u ? text_cov1(a, il, is, 0.06f)
            : mixf(text_cov1(a, il, is, 0.94f), text_cov1(a, il, is, 0.06f), t);
    }
    return l->t;
}
// How much shows at `px` of a line that slides: its clip has the reach of the fade at either side as corners below zero.
static inline bool soft_sided(const Clip *c) { return !c->none && (c->r.radii[0] < 0.0f || c->r.radii[1] < 0.0f); }
static inline float side_fade(const Clip *c, float px) {
    float l = -c->r.radii[0], r = -c->r.radii[1], a = 1.0f;
    if (l > 0.0f) a = minf(a, (px - c->r.rect[0]) / l);
    if (r > 0.0f) a = minf(a, (c->r.rect[0] + c->r.rect[2] - px) / r);
    return clamp01(a);
}
static void glyph_bounds(const GlyphInst *q, int *x0, int *y0, int *x1, int *y1) {
    float fx = floorf(q->pos[0]), fy = floorf(q->pos[1]);
    *x0 = (int)fx; *y0 = (int)fy;
    *x1 = *x0 + (int)(float)q->size[0] + (q->pos[0] > fx); *y1 = *y0 + (int)(float)q->size[1] + (q->pos[1] > fy);
}
// An emoji: premultiplied BGRA in the atlas, four bytes a pixel, as faint as the text it is in.
static void draw_color_glyph(UiGpu *g, uint32_t *fb, const GlyphInst *q, const Clip *c, int x0, int y0, int x1, int y1) {
    const uint8_t *atlas = ui_text_atlas(g->text);
    int ox = (int)q->pos[0], oy = (int)q->pos[1];
    int ax = (int)((float)q->uv_pos[0] * (float)UI_ATLAS_DIM + 0.5f), ay = (int)((float)q->uv_pos[1] * (float)UI_ATLAS_DIM + 0.5f);
    uint32_t feather = (q->clip_ix >> 16) & 0x3fffu;
    float alpha = (float)q->color[3], caa = 0.5f / maxf(g->scale, 1.0f);
    bool sides = soft_sided(c);
    for (int y = y0; y < y1; y++) {
        uint32_t *row = fb + (size_t)y * g->px_w;
        const uint8_t *src = atlas + (size_t)(ay + y - oy) * UI_ATLAS_DIM + ax;
        float py = ((float)y + 0.5f) * g->pty, rs = alpha;
        if (feather && !c->none) rs *= clamp01(minf(py - c->r.rect[1], c->r.rect[1] + c->r.rect[3] - py) * (64.0f / (float)feather));
        for (int x = x0; x < x1; x++) {
            const uint8_t *p = src + (x - ox) * 4;
            if (!p[3]) continue;
            float a = (float)p[3] / 255.0f, k = rs;
            if (!c->none) k *= clip_cov(&c->r, ((float)x + 0.5f) * g->ptx, py, caa);
            if (sides) k *= side_fade(c, ((float)x + 0.5f) * g->ptx);
            V4 col = { srgb_f(minf((float)p[2] / (float)p[3], 1.0f)) * a, srgb_f(minf((float)p[1] / (float)p[3], 1.0f)) * a, srgb_f(minf((float)p[0] / (float)p[3], 1.0f)) * a, a };
            blend(&row[x], col * k);
        }
    }
}
static void draw_glyph(UiGpu *g, uint32_t *fb, const GlyphInst *q, int x0, int y0, int x1, int y1) {
    Clip c = clip_slot(g, q->clip_ix & 0xffffu, false);
    if (!clip_box(g, &c, &x0, &y0, &x1, &y1)) return;
    if ((float)q->uv_size[0] < 0.0f) { draw_color_glyph(g, fb, q, &c, x0, y0, x1, y1); return; }
    const uint8_t *atlas = ui_text_atlas(g->text);
    V4 col = v4(q->color);
    const float *lut = ink_lut(q, col);
    int ox = (int)floorf(q->pos[0]), oy = (int)floorf(q->pos[1]), gw = (int)(float)q->size[0], gh = (int)(float)q->size[1];
    int ax = (int)((float)q->uv_pos[0] * (float)UI_ATLAS_DIM + 0.5f), ay = (int)((float)q->uv_pos[1] * (float)UI_ATLAS_DIM + 0.5f);
    float tx = q->pos[0] - (float)ox, ty = q->pos[1] - (float)oy, caa = 0.5f / g->scale;
    uint32_t feather = (q->clip_ix >> 16) & 0x3fffu, sol = solid(col);
    bool sides = soft_sided(&c), moving = tx > 0.0f || ty > 0.0f, opaque = col[3] >= 0.9995f;
#define AT(cx, cy) ((cx) >= 0 && (cx) < gw && (cy) >= 0 && (cy) < gh ? (float)atlas[(size_t)(ay + (cy)) * UI_ATLAS_DIM + (size_t)(ax + (cx))] : 0.0f)
    for (int y = y0; y < y1; y++) {
        uint32_t *row = fb + (size_t)y * g->px_w;
        const uint8_t *src = atlas + (size_t)(ay + y - oy) * UI_ATLAS_DIM + ax - ox;
        float py = ((float)y + 0.5f) * g->pty, rs = 1.0f;
        if (feather && !c.none) rs = clamp01(minf(py - c.r.rect[1], c.r.rect[1] + c.r.rect[3] - py) * (64.0f / (float)feather));
        int fx0 = x0, fx1 = x1;
        clip_full(g, &c, py, &fx0, &fx1);
        for (int x = x0; x < x1; x++) {
            float k;
            if (moving) {
                int cx = x - ox, cy = y - oy;
                float v = mixf(mixf(AT(cx, cy), AT(cx - 1, cy), tx), mixf(AT(cx, cy - 1), AT(cx - 1, cy - 1), tx), ty);
                int i = (int)v;
                k = i >= 255 ? lut[255] : mixf(lut[i], lut[i + 1], v - (float)i);
            } else {
                uint8_t v = src[x];
                if (!v) continue;
                k = lut[v];
            }
            k *= rs;
            if (x < fx0 || x >= fx1) k *= clip_cov(&c.r, ((float)x + 0.5f) * g->ptx, py, caa);
            if (sides) k *= side_fade(&c, ((float)x + 0.5f) * g->ptx);
            if (k <= 0.002f) continue;
            if (k >= 0.9999f && opaque) row[x] = sol;
            else blend(&row[x], col * k);
        }
    }
#undef AT
}

// ---- the picture, tile by tile ----
static inline uint64_t mix64(uint64_t h, uint64_t v) {
    h = (h ^ v) * 0x9E3779B97F4A7C15uLL;
    return h ^ (h >> 32);
}
static uint64_t hash_of(uint64_t h, const void *p, size_t n) {
    const uint8_t *b = p;
    for (; n >= 8; n -= 8, b += 8) { uint64_t v; memcpy(&v, b, 8); h = mix64(h, v); }
    if (n) { uint64_t v = 0; memcpy(&v, b, n); h = mix64(h, v); }
    return h;
}

// In soft_layers.inc.
static int layer_of(UiGpu *g, uint32_t type, uint32_t ix, int x0, int y0, int x1, int y1);
static uint64_t layer_hash(UiGpu *g, const Layer *l, uint32_t type, uint32_t ix, const Clip *c);
// Adds one instance to the frame and to the fingerprint of every tile it touches, or of its layer.
static void push_cmd(UiGpu *g, uint32_t type, uint32_t ix) {
    int x0, y0, x1, y1;
    Clip c;
    uint64_t h = 0x51ed27uLL + type;
    if (type == C_QUAD) {
        QuadInst q = g->quads[ix];
        quad_bounds(g, &q, &x0, &y0, &x1, &y1);
        c = clip_inst(g, q.flags, q.clip);
        q.flags &= 0xffu; q.clip = (blood_f32x4){ 0 };
        h = hash_of(h, &q, sizeof(q));
    } else if (type == C_TRI) {
        TriInst t = g->tris[ix];
        tri_bounds(g, &t, &x0, &y0, &x1, &y1);
        c = t.meta[0] == UI_NO_CLIP ? (Clip){ .none = true } : clip_slot(g, t.meta[0] & 0xffffu, false);
        h = hash_of(h, &t, 48);
    } else if (type == C_IMAGE) {
        ImageInst m = g->imgs[ix];
        uint32_t slot = image_index(m.image);
        if (slot == UINT32_MAX || !g->images[slot].px) return;
        image_bounds(g, &m, &x0, &y0, &x1, &y1);
        c = clip_inst(g, m.flags, m.clip);
        m.flags = 0; m.image = 0; m.clip = (blood_f32x4){ 0 };
        h = hash_of(mix64(h, g->images[slot].gen), &m, sizeof(m));
    } else if (type == C_STROKE) {
        StrokeInst s = g->s_src[ix];
        stroke_bounds(g, &s, &x0, &y0, &x1, &y1);
        c = s.meta[0] == UI_NO_CLIP ? (Clip){ .none = true } : clip_slot(g, s.meta[0], false);
        s.meta[0] = 0; s.meta[2] &= 0xffu;
        h = hash_of(h, &s, sizeof(s));
    } else {
        GlyphInst q = g->glyphs[ix];
        glyph_bounds(&q, &x0, &y0, &x1, &y1);
        c = clip_slot(g, q.clip_ix & 0xffffu, false);
        q.clip_ix &= 0xffff0000u;
        h = hash_of(mix64(h, g->atlas_gen), &q, sizeof(q));
    }
    if (!clip_box(g, &c, &x0, &y0, &x1, &y1)) return;
    x0 = maxi(x0, 0); y0 = maxi(y0, 0); x1 = mini(x1, (int)g->px_w); y1 = mini(y1, (int)g->px_h);
    if (x0 >= x1 || y0 >= y1) return;
    if (!c.none) h = hash_of(h, &c.r, sizeof(c.r));
    if (g->cmd_n == g->cmd_cap) {
        uint32_t cap = g->cmd_cap ? g->cmd_cap * 2u : 1024u;
        Cmd *n = realloc(g->cmds, (size_t)cap * sizeof(Cmd));
        if (!n) return;
        g->cmds = n; g->cmd_cap = cap;
    }
    int layer = g->layer_n || type == C_QUAD ? layer_of(g, type, ix, x0, y0, x1, y1) : 0;
    g->cmds[g->cmd_n++] = (Cmd){ x0, y0, x1, y1, type, ix, layer };
    if (layer) {
        Layer *l = &g->layers[layer - 1];
        l->hash = mix64(l->hash, layer_hash(g, l, type, ix, &c));
        return;
    }
    for (int ty = y0 / TILE; ty <= (y1 - 1) / TILE; ty++)
        for (int tx = x0 / TILE; tx <= (x1 - 1) / TILE; tx++) {
            uint64_t *t = &g->want[(uint32_t)ty * g->cols + (uint32_t)tx];
            *t = mix64(*t, h);
        }
}

static void push_range(UiGpu *g, uint32_t type, uint32_t first, uint32_t count) {
    for (uint32_t i = 0; i < count; i++) push_cmd(g, type, first + i);
}

static void push_layer(
    UiGpu *g, uint32_t qi, uint32_t qn, uint32_t ti, uint32_t tn, uint32_t ii, uint32_t in, uint32_t si, uint32_t sn,
    uint32_t ig_start, uint32_t ig_n, uint32_t g_start, uint32_t g_n, uint32_t max_band, const uint32_t *mask,
    const uint32_t *ig_mask, const uint32_t *ig_first, const uint32_t *ig_count, const uint32_t *g_mask, const uint32_t *g_first, const uint32_t *g_count
) {
    if (max_band == 0u) {
        push_range(g, C_QUAD, qi, qn); push_range(g, C_TRI, ti, tn); push_range(g, C_IMAGE, ii, in);
        push_range(g, C_STROKE, si, sn); push_range(g, C_GLYPH, ig_start, ig_n); push_range(g, C_GLYPH, g_start, g_n);
        return;
    }
    uint32_t qe = qi + qn, te = ti + tn, ie = ii + in, se = si + sn;
    for (uint32_t b = ui_band_mask_next(mask, 0u); b <= UI_MAX_DRAW_BAND; b = ui_band_mask_next(mask, b + 1u)) {
        uint32_t e = ui_quad_band_end(g->quads, qi, qe, b);   push_range(g, C_QUAD, qi, e - qi); qi = e;
        if (ti < te) { e = ui_tri_band_end(g->tris, ti, te, b); push_range(g, C_TRI, ti, e - ti); ti = e; }
        e = ui_image_band_end(g->imgs, ii, ie, b);            push_range(g, C_IMAGE, ii, e - ii); ii = e;
        if (si < se) { e = ui_stroke_band_end(g->s_src, si, se, b); push_range(g, C_STROKE, si, e - si); si = e; }
        if (ig_first && ui_band_mask_has(ig_mask, b)) push_range(g, C_GLYPH, ig_first[b], ig_count[b]);
        if (ui_band_mask_has(g_mask, b)) push_range(g, C_GLYPH, g_first[b], g_count[b]);
    }
}

// Whether a box hides everything under it between these pixels.
static bool covers(const UiGpu *g, const Cmd *cmd, int x0, int y0, int x1, int y1) {
    if (cmd->type != C_QUAD || cmd->x0 > x0 || cmd->y0 > y0 || cmd->x1 < x1 || cmd->y1 < y1) return false;
    const QuadInst *q = &g->quads[cmd->ix];
    if (q->kind != 0u || (float)q->fill[3] < 0.9995f) return false;
    // Clear of its corners, border and edges on every side.
    float in = maxf(maxf((float)q->radii[0], (float)q->radii[1]), maxf((float)q->radii[2], (float)q->radii[3])) + maxf((float)q->border[0], 0.0f) + 1.0f;
    float ax = (float)x0 * g->ptx, ay = (float)y0 * g->pty, bx = (float)x1 * g->ptx, by = (float)y1 * g->pty;
    if (ax < q->rect[0] + in || ay < q->rect[1] + in || bx > q->rect[0] + q->rect[2] - in || by > q->rect[1] + q->rect[3] - in) return false;
    Clip c = clip_inst(g, q->flags, q->clip);
    if (c.none) return true;
    int fx0 = x0, fx1 = x1, gx0 = x0, gx1 = x1;
    clip_full(g, &c, ay + 0.5f * g->pty, &fx0, &fx1);
    clip_full(g, &c, by - 0.5f * g->pty, &gx0, &gx1);
    return fx0 <= x0 && fx1 >= x1 && gx0 <= x0 && gx1 >= x1;
}

// Draws what belongs to `layer`, or to none when it is 0, over `bg`.
// `near` lists the parts that may lie here, `near_n` of them; without it, all are gone through.
static void raster(UiGpu *g, uint32_t *fb, int layer, uint32_t bg, const uint32_t *near, uint32_t near_n, int x0, int y0, int x1, int y1) {
#define NEAR(i) (&g->cmds[near ? near[i] : (i)])
    // From the last box that hides all that is under it. The window's own backgrounds lie several deep.
    uint32_t from = near_n;
    while (from > 0 && (NEAR(from - 1)->layer != layer || !covers(g, NEAR(from - 1), x0, y0, x1, y1))) from--;
    if (from > 0) from--;
    else {
        for (int y = y0; y < y1; y++) { uint32_t *r = fb + (size_t)y * g->px_w; for (int x = x0; x < x1; x++) r[x] = bg; }
    }
    for (uint32_t i = from; i < near_n; i++) {
        const Cmd *c = NEAR(i);
        if (c->layer != layer) continue;
        int a = maxi(c->x0, x0), b = maxi(c->y0, y0), d = mini(c->x1, x1), e = mini(c->y1, y1);
        if (a >= d || b >= e) continue;
        switch (c->type) {
        case C_QUAD:   if (g->quads[c->ix].kind == 1u) draw_hole(g, fb, &g->quads[c->ix], a, b, d, e);
                       else draw_quad(g, fb, &g->quads[c->ix], a, b, d, e); break;
        case C_TRI:    draw_tri(g, fb, &g->tris[c->ix], a, b, d, e); break;
        case C_IMAGE:  draw_image(g, fb, &g->imgs[c->ix], a, b, d, e); break;
        case C_STROKE: draw_stroke(g, fb, &g->s_src[c->ix], a, b, d, e); break;
        default:       draw_glyph(g, fb, &g->glyphs[c->ix], a, b, d, e); break;
        }
    }
#undef NEAR
}

// Calls out with each rectangle, in pixels, of tiles that differ between want and have.
typedef void (*TileRect)(UiGpu *g, void *ctx, int x0, int y0, int x1, int y1);
static uint32_t each_changed(UiGpu *g, const uint64_t *have, TileRect fn, void *ctx) {
    uint32_t n = 0;
    uint8_t *done = calloc(g->rows, g->cols);
    if (!done) return 0;
#define DIFF(r, c) (!done[(r) * g->cols + (c)] && g->want[(r) * g->cols + (c)] != have[(r) * g->cols + (c)])
    for (uint32_t r = 0; r < g->rows; r++) for (uint32_t c = 0; c < g->cols; c++) {
        if (!DIFF(r, c)) continue;
        uint32_t ce = c + 1, re = r + 1;
        while (ce < g->cols && DIFF(r, ce)) ce++;
        for (; re < g->rows; re++) {
            bool all = true;
            for (uint32_t k = c; k < ce && all; k++) all = DIFF(re, k);
            if (!all) break;
        }
        for (uint32_t k = r; k < re; k++) memset(done + k * g->cols + c, 1, ce - c);
        fn(g, ctx, (int)c * TILE, (int)r * TILE, mini((int)ce * TILE, (int)g->px_w), mini((int)re * TILE, (int)g->px_h));
        n++;
    }
#undef DIFF
    free(done);
    return n;
}
// In blocks, small enough that one box often covers a whole one.
#define BLOCK (TILE * 6)
static void raster_blocks(UiGpu *g, uint32_t *fb, int layer, uint32_t bg, int x0, int y0, int x1, int y1) {
    // What lies in a row of blocks is looked up once for all of them.
    uint32_t *near = x1 - x0 > BLOCK ? malloc((size_t)g->cmd_n * sizeof(*near) + 1u) : NULL;
    for (int y = y0; y < y1; y += BLOCK) {
        int e = mini(y + BLOCK, y1);
        uint32_t n = near ? 0u : g->cmd_n;
        if (near) for (uint32_t i = 0; i < g->cmd_n; i++) {
            const Cmd *c = &g->cmds[i];
            near[n] = i;
            n += (c->y0 < e) & (c->y1 > y) & (c->x0 < x1) & (c->x1 > x0);
        }
        for (int x = x0; x < x1; x += BLOCK) raster(g, fb, layer, bg, near, n, x, y, mini(x + BLOCK, x1), e);
    }
    free(near);
}
static void raster_rect(UiGpu *g, void *ctx, int x0, int y0, int x1, int y1);

#include "soft_threads.inc"

static void raster_rect(UiGpu *g, void *ctx, int x0, int y0, int x1, int y1) {
    if (par.noting && par_push(&par.rects, &par.rect_n, &par.rect_cap, (ParJob){ x0, y0, x1, y1 })) {
        par.rect_px += (uint64_t)(x1 - x0) * (uint64_t)(y1 - y0);
        return;
    }
    raster_blocks(g, ctx, 0, g->transparent ? 0u : 0xff161618u, x0, y0, x1, y1);
}

#include "soft_layers.inc"
#include "soft_scroll.inc"
