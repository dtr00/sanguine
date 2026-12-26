// Moves what has scrolled instead of drawing it again; soft_raster.inc includes this at its end. Each row of pixels in
// an upright strip gets a fingerprint of what is drawn on it, told from where each part begins, so equal ones look the
// same at any height and can be copied. A part that comes out another way at another height (a stroke, or anything
// with grain in it) is told from the top of the window, and never copied elsewhere.

#define ROLL_WIDE   256
// The room a scroll bar takes at the right of a list: a strip of its own, for its thumb to cost little.
#define ROLL_BAR    24
// Less than this many tiles or rows is drawn sooner than looked into.
#define ROLL_TILES  96u
#define ROLL_ROWS   16
#define ROLL_WAYS   4
#define ROLL_SLOTS  4096u

static void drop_roll(Roll *r) { free(r->v); *r = (Roll){ 0 }; }

// Whether arithmetic with `v`, in points, comes out the same after moving by whole pixels: it has few enough binary places.
static inline bool roll_exact(float v) { return fabsf(v) < 16384.0f && v * 256.0f == floorf(v * 256.0f); }

static void roll_edge(Roll *r, int x, int w) {
    if (x <= 0 || x >= w || r->n >= ROLL_STRIPS) return;
    int i = r->n;
    while (i > 0 && r->x[i - 1] > x) i--;
    if (i > 0 && r->x[i - 1] == x) return;
    memmove(&r->x[i + 1], &r->x[i], (size_t)(r->n - i) * sizeof(int));
    r->x[i] = x; r->n++;
}
// Cuts the window where its large clips begin and end, as what scrolls does, and what is still wide into pieces.
static void roll_cut(const UiGpu *g, Roll *r) {
    int w = (int)g->px_w;
    r->n = 1; r->x[0] = 0;
    for (uint32_t i = 0; i < g->cn; i++) {
        blood_f32x4 q = g->clips[i].rect;
        if (!(q[2] >= 160.0f * g->ptx && q[3] >= 160.0f * g->pty)) continue;
        int end = end_px(q[0] + q[2], g->ptx);
        roll_edge(r, first_px(q[0], g->ptx), w); roll_edge(r, end - ROLL_BAR, w); roll_edge(r, end, w);
    }
    for (int i = 0; i < r->n; i++) if ((i + 1 < r->n ? r->x[i + 1] : w) - r->x[i] > ROLL_WIDE) roll_edge(r, r->x[i] + ROLL_WIDE, w);
    r->x[r->n] = w;
}

// What one part puts into the fingerprints of the rows it is on.
typedef struct {
    int      y0, y1;       // its rows
    uint64_t rows, same;   // for a row told from `from`, and for one between `in0` and `in1`, which are all alike
    int      from, in0, in1;
    int      ox0, ox1;     // between these columns such a row hides all that is under it
    uint64_t corner;       // the same for its clip: a row its corners cut into is told from `cfrom`
    int      cfrom, cin0, cin1;
} RollPart;

// Goes from `y`, in points, to the row of pixels it is in, and mixes in how far into that row it is.
static inline int roll_from(const UiGpu *g, float y, uint64_t *h) {
    float py = y / g->pty, row = floorf(py), in = py - row;
    uint32_t bits;
    memcpy(&bits, &in, 4u);
    *h = mix64(*h, bits);
    return (int)row;
}

static RollPart roll_part(const UiGpu *g, const Cmd *cmd) {
    RollPart p = { .y0 = cmd->y0, .y1 = cmd->y1, .cin0 = cmd->y0, .cin1 = cmd->y1 };
    uint64_t h = mix64(0x51ed27uLL + cmd->type, (uint64_t)(uint32_t)cmd->x0 << 32 | (uint32_t)cmd->x1);
    bool moves = true;
    Clip c;
    if (cmd->type == C_QUAD) {
        QuadInst q = g->quads[cmd->ix];
        c = clip_inst(g, q.flags, q.clip);
        q.flags &= 0xffu; q.clip = (blood_f32x4){ 0 };
        V4 radii = v4(q.radii), border = v4(q.border), shadow = v4(q.shadow);
        float y = q.rect[1], tall = q.rect[3];
        if (q.kind == 0u && !(shadow[0] > 0.01f && shadow[3] > 0.001f)) {
            // Clear of its corners and border every row is the same, however tall the box.
            float edge = maxf(maxf(radii[0], radii[1]), maxf(radii[2], radii[3])) + maxf(border[0], 0.0f) + 1.0f;
            int m = (int)ceilf(edge / g->pty) + 2;
            q.rect[1] = q.rect[3] = 0.0f;
            p.same = hash_of(h, &q, sizeof(q));
            p.in0 = maxi(first_px(y, g->pty) + m, p.y0); p.in1 = mini(end_px(y + tall, g->pty) - m, p.y1);
            if ((float)q.fill[3] >= 0.9995f) {
                p.ox0 = maxi(first_px(q.rect[0] + edge + 2.0f * g->ptx, g->ptx), cmd->x0);
                p.ox1 = mini(end_px(q.rect[0] + q.rect[2] - edge - 2.0f * g->ptx, g->ptx), cmd->x1);
            }
            q.rect[3] = tall;
        } else moves = false;
        moves = moves && roll_exact(y) && roll_exact(tall);
        q.rect[1] = moves ? 0.0f : y;
        h = hash_of(h, &q, sizeof(q));
        if (moves) p.from = roll_from(g, y, &h);
    } else if (cmd->type == C_TRI) {
        TriInst t = g->tris[cmd->ix];
        c = t.meta[0] == UI_NO_CLIP ? (Clip){ .none = true } : clip_slot(g, t.meta[0] & 0xffffu, false);
        moves = roll_exact(t.a[1]) && roll_exact(t.b[1]) && roll_exact(t.c[1]);
        if (moves) {
            p.from = roll_from(g, t.a[1], &h);
            float top = (float)p.from * g->pty;
            t.a[1] -= top; t.b[1] -= top; t.c[1] -= top;
        }
        h = hash_of(h, &t, 48);
    } else if (cmd->type == C_IMAGE) {
        ImageInst m = g->imgs[cmd->ix];
        c = clip_inst(g, m.flags, m.clip);
        h = mix64(h, g->images[image_index(m.image)].gen);
        m.flags = 0; m.image = 0; m.clip = (blood_f32x4){ 0 };
        moves = roll_exact(m.rect[1]) && roll_exact(m.rect[3]);
        if (moves) { p.from = roll_from(g, m.rect[1], &h); m.rect[1] = 0.0f; }
        h = hash_of(h, &m, sizeof(m));
    } else if (cmd->type == C_STROKE) {
        StrokeInst s = g->s_src[cmd->ix];
        c = s.meta[0] == UI_NO_CLIP ? (Clip){ .none = true } : clip_slot(g, s.meta[0], false);
        s.meta[0] = 0; s.meta[2] &= 0xffu;
        moves = false;
        h = hash_of(h, &s, sizeof(s));
    } else {
        GlyphInst q = g->glyphs[cmd->ix];
        c = clip_slot(g, q.clip_ix & 0xffffu, false);
        // One that fades toward the edges of its clip is told from there.
        moves = !((q.clip_ix >> 16) & 0x3fffu) && !soft_sided(&c) && roll_exact(q.pos[1]);
        q.clip_ix &= 0xffff0000u;
        if (moves) { float row = floorf(q.pos[1]); p.from = (int)row; q.pos[1] -= row; }
        h = hash_of(mix64(h, g->atlas_gen), &q, sizeof(q));
    }
    if (!moves) h = mix64(h, 0x66697865uLL);
    if (!c.none && (c.round || !moves)) {
        ClipRect r = c.r;
        float y = r.rect[1], tall = r.rect[3];
        bool still = !moves || !roll_exact(y) || !roll_exact(tall);
        // Between its corners only its sides count.
        r.rect[1] = r.rect[3] = 0.0f;
        uint64_t sides = hash_of(0x636c6970uLL, &r, sizeof(r));
        h = mix64(h, sides); p.same = mix64(p.same, sides);
        r.rect[3] = tall;
        if (still) r.rect[1] = y;
        p.corner = hash_of(0x636c6970uLL, &r, sizeof(r)) | 1u;
        if (!still) p.cfrom = roll_from(g, y, &p.corner);
        else if (!moves) h = mix64(h, p.corner);
        int m = (int)ceilf(c.mr / g->pty) + 2;
        p.cin0 = maxi(first_px(y, g->pty) + m, p.y0); p.cin1 = mini(end_px(y + tall, g->pty) - m, p.y1);
        if (c.round) {
            // Its sides soften the outermost pixels.
            p.ox0 = maxi(p.ox0, first_px(r.rect[0], g->ptx) + 2); p.ox1 = mini(p.ox1, end_px(r.rect[0] + r.rect[2], g->ptx) - 2);
        }
    }
    p.rows = h;
    return p;
}

static void roll_mix(uint64_t *v, const RollPart *p, int y0, int y1, bool hides) {
    for (int y = y0; y < y1;) {
        bool in = y >= p->in0 && y < p->in1, cin = y >= p->cin0 && y < p->cin1;
        int e = in ? mini(y1, p->in1) : y < p->in0 ? mini(y1, p->in0) : y1;
        e = cin ? mini(e, p->cin1) : y < p->cin0 ? mini(e, p->cin0) : e;
        if (in && cin && hides) {
            uint64_t k = mix64(0x2545F4914F6CDD1DuLL, p->same);
            for (; y < e; y++) v[y] = k;
        } else if (in && cin) {
            for (; y < e; y++) v[y] = mix64(v[y], p->same);
        } else {
            uint64_t base = in ? p->same : p->rows;
            uint32_t a = in ? 0u : 1u, b = cin ? 0u : 1u;
            for (; y < e; y++) {
                uint64_t k = base ^ (uint64_t)(uint32_t)((y - p->from) * (int)a + (int)a) * 0xD6E8FEB86659FD93uLL;
                if (b) k = mix64(k, p->corner ^ (uint64_t)(uint32_t)(y - p->cfrom + 1) * 0xA0761D6478BD642FuLL);
                v[y] = mix64(v[y], k);
            }
        }
    }
}

// Fills `r`, in the memory of `spare` if that is as large.
static bool roll_rows(const UiGpu *g, Roll *r, Roll *spare) {
    roll_cut(g, r);
    int h = r->h = (int)g->px_h;
    if (spare->v && spare->n == r->n && spare->h == h) { r->v = spare->v; spare->v = NULL; }
    else r->v = malloc((size_t)r->n * (size_t)h * 8u);
    drop_roll(spare);
    if (!r->v) return false;
    for (size_t i = 0; i < (size_t)r->n * (size_t)h; i++) r->v[i] = 0x2545F4914F6CDD1DuLL;
    for (uint32_t i = 0; i < g->cmd_n; i++) {
        const Cmd *c = &g->cmds[i];
        RollPart p = roll_part(g, c);
        for (int s = 0; s < r->n; s++) {
            if (c->x1 <= r->x[s]) break;
            if (c->x0 < r->x[s + 1]) roll_mix(r->v + (size_t)s * (size_t)h, &p, p.y0, p.y1, p.ox0 <= r->x[s] && p.ox1 >= r->x[s + 1]);
        }
    }
    for (size_t i = 0; i < (size_t)r->n * (size_t)h; i++) r->v[i] |= !r->v[i];
    return true;
}

static bool roll_alike(const Roll *a, const Roll *b) {
    return a->v && b->v && a->n == b->n && a->h == b->h && memcmp(a->x, b->x, (size_t)(a->n + 1) * sizeof(int)) == 0;
}

// How far down the rows of `now` lie in `was`, by what most of those say that are there only once; 0 when few do.
static int roll_way(const uint64_t *now, const uint64_t *was, int h, int16_t *slots, uint16_t *votes) {
    memset(slots, 0, ROLL_SLOTS * sizeof(*slots));
    memset(votes, 0, (size_t)h * 2u * sizeof(*votes));
    for (int y = 1; y < h; y++) {
        if (!was[y] || was[y] == was[y - 1]) continue;
        for (uint32_t k = (uint32_t)was[y], i = 0; i < 4u; i++, k++) {
            int16_t *s = &slots[k & (ROLL_SLOTS - 1u)];
            if (!*s) { *s = (int16_t)y; break; }
            if (was[abs(*s)] == was[y]) { *s = (int16_t)-abs(*s); break; }
        }
    }
    int best = 0;
    for (int y = 1; y < h; y++) {
        if (now[y] == now[y - 1] || now[y] == was[y]) continue;
        for (uint32_t k = (uint32_t)now[y], i = 0; i < 4u; i++, k++) {
            int s = slots[k & (ROLL_SLOTS - 1u)];
            if (!s) break;
            if (was[abs(s)] != now[y]) continue;
            if (s > 0 && ++votes[s - y + h] > votes[best + h]) best = s - y;
            break;
        }
    }
    return votes[best + h] >= ROLL_ROWS / 2 ? best : 0;
}

// Brings the picture `px`, of which `own` is true, to the rows in `now`, out of `from`: the last picture drawn, of which `was`
// is true and which may be the same one. False when little can be had there, and nothing was done.
static bool roll_move(UiGpu *g, uint32_t *px, const Roll *own, const uint32_t *from, const Roll *was, const Roll *now, size_t differ_px) {
    if (!roll_alike(was, now)) return false;
    int n = now->n, h = now->h, ways[ROLL_WAYS] = { 0 }, way_n = 1, way[ROLL_STRIPS];
    if (h > INT16_MAX) return false;
    bool known = roll_alike(own, now);
    size_t votes_size = (size_t)h * 2u * sizeof(uint16_t), slots_size = ROLL_SLOTS * sizeof(int16_t);
    uint8_t *room = malloc(votes_size + slots_size + (size_t)n * (size_t)h);
    if (!room) return false;
    uint16_t *votes = (uint16_t *)room;
    int16_t *slots = (int16_t *)(room + votes_size);
    uint8_t *stale = room + votes_size + slots_size;
    size_t moved = 0, left = 0;
    // The first time round finds the ways things moved, the second takes the best for each strip.
    for (int pass = 0; pass < 2; pass++) for (int s = 0; s < n; s++) {
        const uint64_t *a = now->v + (size_t)s * (size_t)h, *b = was->v + (size_t)s * (size_t)h;
        uint8_t *st = stale + (size_t)s * (size_t)h;
        int best = 0, most = 0, differ = 0;
        if (!pass) {
            const uint64_t *o = known ? own->v + (size_t)s * (size_t)h : NULL;
            for (int y = 0; y < h; y++) st[y] = !o || a[y] != o[y];
        }
        for (int y = 0; y < h; y++) differ += st[y];
        way[s] = 0;
        if (!differ) continue;
        for (int i = 0; i < way_n; i++) {
            int hits = 0, d = ways[i];
            for (int y = maxi(0, -d); y < mini(h, h - d); y++) hits += st[y] & (a[y] == b[y + d]);
            if (hits > most) { most = hits; best = d; }
        }
        if (pass) {
            size_t wide = (size_t)(now->x[s + 1] - now->x[s]);
            way[s] = best;
            moved += (size_t)most * wide; left += (size_t)(differ - most) * wide;
        } else if (differ - most >= ROLL_ROWS && most * 4 < differ * 3 && way_n < ROLL_WAYS) {
            int d = roll_way(a, b, h, slots, votes);
            bool had = false;
            for (int i = 0; i < way_n; i++) had = had || ways[i] == d;
            if (!had) ways[way_n++] = d;
        }
    }
    if (moved < ROLL_TILES * TILE * TILE || left >= differ_px) { free(room); return false; }
    size_t line = g->px_w;
    for (int s = 0; s < n; s++) {
        const uint64_t *a = now->v + (size_t)s * (size_t)h, *b = was->v + (size_t)s * (size_t)h;
        uint8_t *st = stale + (size_t)s * (size_t)h;
        int d = way[s], x = now->x[s];
        size_t wide = (size_t)(now->x[s + 1] - x) * 4u;
        // From the side it moves toward, so that within one picture no row is written before it was read.
        for (int k = 0; k < h; k++) {
            int y = d >= 0 ? k : h - 1 - k;
            if (!st[y] || y + d < 0 || y + d >= h || a[y] != b[y + d]) continue;
            if (px != from || d) memcpy(px + (size_t)y * line + x, from + (size_t)(y + d) * line + x, wide);
            st[y] = 0;
        }
    }
    // A row drawn as part of a wider piece is marked 2, and no piece takes it in again: the pieces of one picture
    // never overlap, so that they can be drawn side by side (par_end).
    for (int s = 0; s < n; s++) for (int y = 0; y < h; y++) {
        if (stale[(size_t)s * (size_t)h + (size_t)y] != 1) continue;
        // Over a gap of a few rows, sooner than in two parts.
        int e = y + 1, se = s + 1;
        for (int k = e; k < h && k < e + 6; k++) {
            uint8_t v = stale[(size_t)s * (size_t)h + (size_t)k];
            if (v == 2) break;
            if (v) e = k + 1;
        }
        for (; se < n; se++) {
            uint8_t *st = stale + (size_t)se * (size_t)h;
            if (st[y] != 1 || st[e - 1] != 1) break;
            memset(st + y, 2, (size_t)(e - y));
        }
        raster_rect(g, px, now->x[s], y, now->x[se], e);
        y = e - 1;
    }
    free(room);
    return true;
}

// Brings a picture up to date by what it and the last one drawn, `from`, have already: `have` are the fingerprints of its tiles,
// `roll` and `was` those of the rows of both. False when its changed tiles are still to be drawn. Either way `roll` is then true of it.
// With 'still', nothing has scrolled: only lines and pulsing boxes moved (lines_moved), and the fingerprints of the rows
// they lie on are only forgotten.
static bool roll_frame(UiGpu *g, uint32_t *px, const uint64_t *have, Roll *roll, const uint32_t *from, const Roll *was, bool still) {
    uint32_t differ = 0;
    for (size_t t = 0; t < (size_t)g->rows * g->cols; t++) differ += g->want[t] != have[t];
    if (!differ) return false;
    int exp;
    // Between whole pixels, as at most zooms, a part comes out a little different from row to row.
    if (still || differ < ROLL_TILES || g->layer_n || frexpf(g->pty, &exp) != 0.5f) {
        for (uint32_t r = 0; roll->v && r < g->rows; r++) for (uint32_t c = 0; c < g->cols; c++) {
            size_t t = (size_t)r * g->cols + c;
            if (g->want[t] == have[t]) continue;
            int x = (int)c * TILE, y = (int)r * TILE, e = mini(y + TILE, roll->h);
            for (int s = 0; s < roll->n; s++)
                if (roll->x[s] < x + TILE && roll->x[s + 1] > x && y < e) memset(roll->v + (size_t)s * (size_t)roll->h + y, 0, (size_t)(e - y) * 8u);
        }
        return false;
    }
    Roll now = { 0 };
    bool done = roll_rows(g, &now, &g->roll_spare) && roll_move(g, px, roll, from, was, &now, (size_t)differ * TILE * TILE);
    // The next frame's fingerprints go where these were.
    drop_roll(&g->roll_spare);
    g->roll_spare = *roll;
    *roll = now;
    return done;
}
