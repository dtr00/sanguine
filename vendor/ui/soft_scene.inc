// Turns a frame into what is to be drawn, and keeps what lasts from one to the next, for every host that draws on the
// processor (soft_types.inc). Before this a host defines take_buf and drop_buf, show_buf, which shows the changed tiles of a
// picture and answers how many there were, host_rest and host_give_back for when the window rests, and seen_again.
// UI_SOFT_TRACE=1 prints what each frame took, and when the window rests.
static bool soft_trace(void) {
    static int trace = -1;
    if (trace < 0) trace = getenv("UI_SOFT_TRACE") != NULL;
    return trace;
}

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

// A picture has pages of its own, so that one let go gives its memory back at once: among malloc's blocks, hundreds of
// them would leave holes.
static void drop_image(SoftImage *im) {
    ui_pages_free(im->px, image_bytes(im->w, im->h, im->opaque, im->halved));
    memset(im, 0, sizeof(*im));
}

// What every host's renderer begins with, but for the size in pixels, which the host knows (configure_targets). False when
// something couldn't be had: scene_close then frees the rest.
static bool scene_open(UiGpu *g, uint32_t width_pt, uint32_t height_pt, float scale) {
    make_tables();
    g->max_dim = SOFT_MAX_DIM;
    g->width_pt = width_pt ? width_pt : 1u; g->height_pt = height_pt ? height_pt : 1u;
    g->scale = isfinite(scale) && scale >= 0.25f ? scale : 1.0f;
    g->drawn_ns = now_ns();
    g->glyphs = ui_pages_new(MAX_GLYPHS * sizeof(GlyphInst), true);
    g->clips = ui_pages_new(MAX_CLIPS * sizeof(ClipRect), true);
    g->imgs = calloc(MAX_IMAGE_INSTS, sizeof(ImageInst));
    g->text = ui_text_create(g->scale);
    return g->glyphs && g->clips && g->imgs && g->text;
}

static void scene_close(UiGpu *g) {
    par_rest();
    ui_text_destroy(g->text);
    for (int i = 0; i < MAX_BUFS; i++) drop_buf(&g->bufs[i]);
    for (uint32_t i = 0; i < MAX_IMAGES + UI_MAX_EXTERNAL; i++) drop_image(&g->images[i]);
    free(g->quads); free(g->tris); free(g->strokes); free(g->imgs);
    ui_pages_free(g->glyphs, MAX_GLYPHS * sizeof(GlyphInst)); ui_pages_free(g->clips, MAX_CLIPS * sizeof(ClipRect));
    free(g->cmds); free(g->want); free(g->shown); free(g->listed);
    drop_layers(g);
    drop_roll(&g->roll_spare);
    free(g->lines);
}

static void scene_size(UiGpu *g, uint32_t width_pt, uint32_t height_pt, float scale) {
    if (width_pt) g->width_pt = width_pt;
    if (height_pt) g->height_pt = height_pt;
    if (isfinite(scale) && scale >= 0.25f && scale != g->scale) { g->scale = scale; ui_text_set_scale(g->text, scale); }
}

// How long, in milliseconds, until the window should rest if it draws nothing new: 0 when it is time, -1 when
// there is nothing more to put away.
int ui_gpu_rest_due(const UiGpu *g, bool unseen) {
    if (!g || g->away) return -1;
    if (g->resting) return unseen ? 0 : -1;
    uint64_t idle = now_ns() - g->drawn_ns;
    return idle >= REST_AFTER_NS ? 0 : (int)((REST_AFTER_NS - idle) / 1000000uLL) + 1;
}

// The desktop dropped the window's picture: the next frame hands all of it over again.
void ui_gpu_retire_swapchain(UiGpu *g) {
    if (g && g->shown) memset(g->shown, 0, (size_t)g->rows * g->cols * 8u);
}

// Puts away what a window that draws nothing new can do without, and what the host can load again (host_rest). One nobody
// sees also lets go of its picture, which the desktop has a copy of, and the kept shadows, and draws all of itself once
// when seen again. A seen one keeps those: its next frame may be a pointer moving over it.
void ui_gpu_rest(UiGpu *g, bool unseen) {
    if (!g || g->away || (g->resting && !unseen)) return;
    g->resting = true;
    for (int i = 0; i < MAX_BUFS; i++) drop_roll(&g->bufs[i].roll);
    drop_roll(&g->roll_spare);
    par_rest();
    host_rest(g, unseen);
    for (int i = 0; i < MAX_BUFS; i++) if (i != g->front && g->bufs[i].used && !g->bufs[i].busy) drop_buf(&g->bufs[i]);
    if (unseen) {
        g->away = true;
        forget_shadows();
        bool kept = false;
        for (int i = 0; i < MAX_BUFS; i++) {
            if (g->bufs[i].used && !g->bufs[i].busy) drop_buf(&g->bufs[i]);
            kept = kept || g->bufs[i].used;
        }
        // The desktop's copy is all there is now: the next frame hands it the whole window, not what changed in it.
        if (!kept) ui_gpu_retire_swapchain(g);
    }
    host_give_back();
    if (soft_trace()) fprintf(stderr, "rest: %s\n", unseen ? "unseen" : "seen");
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

// `show` is false for a frame that is only drawn, and not shown.
static uint64_t render_scene(
    UiGpu *g,
    const TriInst *tris, uint32_t tri_count,
    const QuadInst *quads, uint32_t quad_count,
    const TextRun *runs, uint32_t run_count,
    const uint8_t *text_bytes, uint64_t text_len,
    const StrokeInst *strokes, uint32_t stroke_count,
    const ImageInst *images, uint32_t image_count,
    const ClipRect *clips, uint32_t clip_count,
    float sidebar_w_pt, bool show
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
    if (show) {
        changed += show_buf(g, b);
        memcpy(g->shown, g->want, tiles * 8u);
    }
    if (soft_trace()) fprintf(stderr, "frame: list %5.2f ms, draw %5.2f ms, send %5.2f ms, %u items, %u tiles%s\n", (double)(t1 - t0) / 1e6, (double)(t2 - t1) / 1e6, (double)(now_ns() - t2) / 1e6, g->cmd_n, differ, spots ? ", in spots" : moved ? ", moved" : "");
    uint64_t us = (now_ns() - t0) / 1000uLL;
    // A frame the same as the last is no sign of life: an app may send those for as long as it runs. Nor is one that
    // changes only a little of the window (SMALL_PART), unless the window had put its picture away.
    if (changed && ((size_t)differ * SMALL_PART >= tiles || g->away)) {
        g->drawn_ns = t0;
        g->resting = false;
        if (g->away) seen_again();
        g->away = false;
    }
    return us ? us : 1uLL;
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
