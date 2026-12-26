// Fading a box with all that is in it as one picture, for soft_raster.inc, which includes this at its end.

// Where a value lies from `from`, the same wherever both have moved to.
static inline float rel(float v, float from) { return roundf((v - from) * 256.0f); }

// A box that fades as one with all that is in it (UI_FLAG_WHOLE) starts a layer: it and what is drawn on it
// later are drawn once, apart from the window, and each frame of the fade only mixes the two pictures.
static int layer_of(UiGpu *g, uint32_t type, uint32_t ix, int x0, int y0, int x1, int y1) {
    if (type == C_QUAD && (g->quads[ix].flags & UI_FLAG_WHOLE) && g->layer_n < MAX_LAYERS) {
        const QuadInst *q = &g->quads[ix];
        Layer *l = &g->layers[g->layer_n++];
        l->hash = 0x51ed27uLL; l->x = q->rect[0]; l->y = q->rect[1];
        l->alpha = (uint32_t)(clamp01((float)q->border[3]) * 256.0f + 0.5f);
        l->bx0 = first_px(l->x, g->ptx); l->bx1 = end_px(l->x + q->rect[2], g->ptx);
        l->by0 = first_px(l->y, g->pty); l->by1 = end_px(l->y + q->rect[3], g->pty);
        l->x0 = x0; l->y0 = y0; l->x1 = x1; l->y1 = y1;
        return (int)g->layer_n;
    }
    for (uint32_t i = g->layer_n; i > 0; i--) {
        Layer *l = &g->layers[i - 1u];
        if (x0 >= l->bx1 || x1 <= l->bx0 || y0 >= l->by1 || y1 <= l->by0) continue;
        // What covers the box and reaches well past it lies over the window, such as the dimming behind a dialog
        // opened from a menu. In the menu's layer it would fade away with it.
        if (x0 <= l->bx0 && y0 <= l->by0 && x1 >= l->bx1 && y1 >= l->by1 && ((x1 - x0) - (l->bx1 - l->bx0) > 16 || (y1 - y0) - (l->by1 - l->by0) > 16)) continue;
        l->x0 = mini(l->x0, x0); l->y0 = mini(l->y0, y0); l->x1 = maxi(l->x1, x1); l->y1 = maxi(l->y1, y1);
        return (int)i;
    }
    return 0;
}
// The fingerprint of an instance from its layer's corner, so that it stays while the layer moves.
static uint64_t layer_hash(UiGpu *g, const Layer *l, uint32_t type, uint32_t ix, const Clip *c) {
    uint64_t h = 0x51ed27uLL + type;
    float x = l->x, y = l->y;
    if (type == C_QUAD) {
        QuadInst q = g->quads[ix];
        if (q.flags & UI_FLAG_WHOLE) q.border[3] = 0;
        q.flags &= 0xffu; q.clip = (blood_f32x4){ 0 };
        q.rect = (blood_f32x4){ rel(q.rect[0], x), rel(q.rect[1], y), rel(q.rect[2], 0), rel(q.rect[3], 0) };
        h = hash_of(h, &q, sizeof(q));
    } else if (type == C_TRI) {
        TriInst t = g->tris[ix];
        t.a = (blood_f32x2){ rel(t.a[0], x), rel(t.a[1], y) }; t.b = (blood_f32x2){ rel(t.b[0], x), rel(t.b[1], y) }; t.c = (blood_f32x2){ rel(t.c[0], x), rel(t.c[1], y) };
        h = hash_of(h, &t, 48);
    } else if (type == C_IMAGE) {
        ImageInst m = g->imgs[ix];
        h = mix64(h, g->images[image_index(m.image)].gen);
        m.flags = 0; m.image = 0; m.clip = (blood_f32x4){ 0 };
        m.rect = (blood_f32x4){ rel(m.rect[0], x), rel(m.rect[1], y), rel(m.rect[2], 0), rel(m.rect[3], 0) };
        h = hash_of(h, &m, sizeof(m));
    } else if (type == C_STROKE) {
        StrokeInst s = g->s_src[ix];
        s.meta[0] = 0; s.meta[2] &= 0xffu;
        s.ctrl = (blood_f32x4){ rel(s.ctrl[0], x), rel(s.ctrl[1], y), rel(s.ctrl[2], x), rel(s.ctrl[3], y) };
        s.end_w[0] = rel(s.end_w[0], x); s.end_w[1] = rel(s.end_w[1], y);
        h = hash_of(h, &s, sizeof(s));
    } else {
        GlyphInst q = g->glyphs[ix];
        q.clip_ix &= 0xffff0000u;
        q.pos = (blood_f32x2){ rel(q.pos[0], x / g->ptx), rel(q.pos[1], y / g->pty) };
        h = hash_of(mix64(h, g->atlas_gen), &q, sizeof(q));
    }
    if (!c->none) {
        ClipRect r = c->r;
        r.rect = (blood_f32x4){ rel(r.rect[0], x), rel(r.rect[1], y), rel(r.rect[2], 0), rel(r.rect[3], 0) };
        h = hash_of(h, &r, sizeof(r));
    }
    return h;
}

static bool tile_layered(const UiGpu *g, uint32_t r, uint32_t c) {
    int x = (int)c * TILE, y = (int)r * TILE;
    for (uint32_t i = 0; i < g->layer_n; i++) {
        const Layer *l = &g->layers[i];
        if (x < l->x1 && x + TILE > l->x0 && y < l->y1 && y + TILE > l->y0) return true;
    }
    return false;
}
static void drop_layers(UiGpu *g) {
    size_t size = (size_t)g->layer_w * g->layer_h * 4u;
    for (int i = 0; i < MAX_LAYERS; i++) { ui_pages_free(g->sheets[i].px, size); g->sheets[i] = (Sheet){ 0 }; }
    ui_pages_free(g->under, size); free(g->under_hash);
    g->under = NULL; g->under_hash = NULL;
}
// Brings the pictures of the layers, and of the window under them, up to date, and puts how they are mixed
// into the fingerprints of the tiles they are on. Without the memory for it, or without layers, there is nothing to mix.
static void prepare_layers(UiGpu *g) {
    if (!g->layer_n || g->layer_w != g->px_w || g->layer_h != g->px_h) drop_layers(g);
    if (!g->layer_n) return;
    g->layer_w = g->px_w; g->layer_h = g->px_h;
    // As large as the window, for the drawing to need no offsets; only the pages drawn on take room.
    size_t size = (size_t)g->px_w * g->px_h, tiles = (size_t)g->rows * g->cols;
    if (!g->under) g->under = ui_pages_new(size * 4u, true);
    if (!g->under_hash) g->under_hash = calloc(tiles, 8u);
    uint64_t *want = malloc(tiles * 8u);
    bool ok = g->under && g->under_hash && want;
    for (uint32_t i = 0; i < g->layer_n; i++) {
        Layer *l = &g->layers[i];
        Sheet *s = &g->sheets[i];
        if (!s->px) s->px = ui_pages_new(size * 4u, true);
        if (!(ok = ok && s->px)) break;
        // A whole number of pixels from where it was drawn, the same picture will do.
        float dx = (l->x - s->x) / g->ptx, dy = (l->y - s->y) / g->pty;
        uint64_t h = mix64(l->hash, (uint64_t)(uint32_t)(l->x1 - l->x0) << 32 | (uint32_t)(l->y1 - l->y0));
        // At the window's edge less of it was drawn, and what comes into sight as it moves has yet to be.
        h = mix64(h, (uint64_t)(uint32_t)(l->x0 - first_px(l->x, g->ptx)) << 32 | (uint32_t)(l->y0 - first_px(l->y, g->pty)));
        if (h != s->hash || fabsf(dx - roundf(dx)) > 0.01f || fabsf(dy - roundf(dy)) > 0.01f) {
            raster_blocks(g, s->px, (int)i + 1, 0u, l->x0, l->y0, l->x1, l->y1);
            s->hash = h; s->x = l->x; s->y = l->y;
            dx = dy = 0.0f;
        }
        l->dx = (int)roundf(dx); l->dy = (int)roundf(dy);
    }
    if (!ok) {
        // Shown at once rather than not at all.
        for (uint32_t i = 0; i < g->cmd_n; i++) g->cmds[i].layer = 0;
        for (size_t i = 0; i < tiles; i++) g->want[i] = mix64(g->want[i], now_ns());
        g->layer_n = 0;
        free(want);
        drop_layers(g);
        return;
    }
    memcpy(want, g->want, tiles * 8u);
    for (uint32_t r = 0; r < g->rows; r++) for (uint32_t c = 0; c < g->cols; c++) {
        size_t t = (size_t)r * g->cols + c;
        if (!tile_layered(g, r, c)) g->want[t] = g->under_hash[t];
    }
    each_changed(g, g->under_hash, raster_rect, g->under);
    memcpy(g->under_hash, g->want, tiles * 8u);
    memcpy(g->want, want, tiles * 8u);
    free(want);
    for (uint32_t r = 0; r < g->rows; r++) for (uint32_t c = 0; c < g->cols; c++) {
        if (!tile_layered(g, r, c)) continue;
        uint64_t *t = &g->want[(size_t)r * g->cols + c];
        for (uint32_t i = 0; i < g->layer_n; i++) {
            const Layer *l = &g->layers[i];
            *t = mix64(mix64(mix64(*t, g->sheets[i].hash), l->alpha), (uint64_t)(uint32_t)l->x0 << 32 | (uint32_t)l->y0);
        }
    }
}
// `src` over `dst`, `a` of 256 of it. Where it hides all, in the numbers the pixels have, as a browser fades a page.
static void mix_row(uint32_t *restrict dst, const uint32_t *restrict src, int n, uint32_t a, const uint16_t *shade) {
    for (int x = 0; x < n;) {
        uint32_t p = src[x], sa = p >> 24;
        if (sa == 255u) {
            int e = x + 1;
            while (e < n && src[e] >> 24 == 255u) e++;
            uint8_t *restrict d = (uint8_t *)(dst + x);
            const uint8_t *restrict s = (const uint8_t *)(src + x);
            uint16_t k = (uint16_t)a, m = (uint16_t)(256u - a);
            for (int i = 0; i < (e - x) * 4; i++) d[i] = (uint8_t)((uint16_t)(d[i] * m + s[i] * k + 128u) >> 8);
            x = e;
            continue;
        }
        if (p) {
            uint32_t d = dst[x], k = shade[sa];
            if (!(p & 0xffffffu)) {
                // A shadow only darkens.
                uint32_t al = (d >> 24) + ((255u - (d >> 24)) * sa * a + 32640u) / 65280u;
                dst[x] = ((d & 0xff00ffu) * k + 0x800080u) >> 8 & 0xff00ffu | (((d >> 8) & 0xffu) * k + 128u) & 0xff00u | al << 24;
            } else {
                float f = (float)a / 256.0f;
                blend(&dst[x], (V4){ dec8[(p >> 16) & 255u] * f, dec8[(p >> 8) & 255u] * f, dec8[p & 255u] * f, (float)sa / 255.0f * f });
            }
        }
        x++;
    }
}
// raster_rect while there are layers: a run of tiles at a time, either mixed or drawn as always.
static void layered_rect(UiGpu *g, void *ctx, int x0, int y0, int x1, int y1) {
    uint32_t *fb = ctx;
    uint16_t shade[MAX_LAYERS][256];
    for (uint32_t i = 0; i < g->layer_n; i++) for (int k = 0; k < 256; k++)
        shade[i][k] = (uint16_t)(powf(1.0f - (float)k / 255.0f * (float)g->layers[i].alpha / 256.0f, 1.0f / 2.4f) * 256.0f + 0.5f);
    for (int y = y0; y < y1; y += TILE) {
        int ye = mini(y + TILE, y1);
        for (int x = x0; x < x1;) {
            bool in = tile_layered(g, (uint32_t)(y / TILE), (uint32_t)(x / TILE));
            int xe = x + TILE;
            while (xe < x1 && tile_layered(g, (uint32_t)(y / TILE), (uint32_t)(xe / TILE)) == in) xe += TILE;
            xe = mini(xe, x1);
            if (!in) raster_rect(g, fb, x, y, xe, ye);
            else for (int r = y; r < ye; r++) {
                uint32_t *row = fb + (size_t)r * g->px_w;
                memcpy(row + x, g->under + (size_t)r * g->px_w + x, (size_t)(xe - x) * 4u);
                for (uint32_t i = 0; i < g->layer_n; i++) {
                    const Layer *l = &g->layers[i];
                    int a = maxi(x, l->x0), b = mini(xe, l->x1);
                    if (r < l->y0 || r >= l->y1 || a >= b) continue;
                    mix_row(row + a, g->sheets[i].px + (size_t)(r - l->dy) * g->px_w + (size_t)(a - l->dx), b - a, l->alpha, shade[i]);
                }
            }
            x = xe;
        }
    }
}
