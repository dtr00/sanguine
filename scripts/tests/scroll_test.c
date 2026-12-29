// Checks vendor/ui/soft_scroll.inc: that a picture brought up to date by moving what scrolled is, to the pixel, the one
// drawn afresh. Run with scripts/tests/scroll. Made-up windows scroll at random under all that can lie over a list.
// So is one where only a few lines sway, as the level meter's do (lines_moved and draw_spots in soft_scene.inc), and a
// window whose lines keep swaying still rests.
#include "../../vendor/ui/linux/wgpu_linux.c"

static uint32_t dice = 1;
static int roll(int n) { dice = dice * 1664525u + 1013904223u; return (int)((dice >> 8) % (uint32_t)n); }

#define MOST 4096
static QuadInst   quads[MOST];   static uint32_t qn;
static ImageInst  images[1000];  static uint32_t in;
static StrokeInst strokes[1000]; static uint32_t sn;
static TriInst    tris[1000];    static uint32_t tn;
static TextRun    runs[1000];    static uint32_t rn;
static ClipRect   clips[1000];   static uint32_t cn;
static char       words[20000];  static uint32_t wn;
static float      unit; // the least step on screen, in points

static uint32_t clip(float x, float y, float w, float h, float r) {
    clips[cn] = (ClipRect){ .rect = { x, y, w, h }, .radii = { r, r, r, r } };
    return cn++;
}
static uint32_t slot(uint32_t c) { return 32u | c << 16; }
static QuadInst *quad(uint32_t c, float x, float y, float w, float h, float r, float ink, float alpha) {
    QuadInst *q = &quads[qn++];
    *q = (QuadInst){ .rect = { x, y, w, h }, .flags = slot(c), .radii = { (_Float16)r, (_Float16)r, (_Float16)r, (_Float16)r },
                     .fill = { (_Float16)(ink * alpha), (_Float16)(ink * alpha * 0.5f), (_Float16)(ink * alpha * 0.8f), (_Float16)alpha } };
    return q;
}
static void picture(uint32_t c, uint32_t id, float x, float y, float side, float alpha) {
    images[in++] = (ImageInst){ .rect = { x, y, side, side }, .uv = { 0, 0, 1, 1 }, .image = id, .flags = slot(c),
                                .tint = { (_Float16)alpha, (_Float16)alpha, (_Float16)alpha, (_Float16)alpha } };
}
static void words_at(uint32_t c, float x, float y, const char *s) {
    size_t n = strlen(s);
    memcpy(words + wn, s, n);
    runs[rn++] = (TextRun){ .rect = { x, y, 220, 18 }, .clip = clips[c].rect, .byte_off = wn, .byte_len = (uint32_t)n, .size_milli = 14 * 16, .rgba = { 230, 230, 230, 255 } };
    wn += (uint32_t)n;
}

typedef struct { float w, h, side, list, fade; int menu, hover, covers, glow; bool whole; } Scene;

// A list `at` far down, as wide as `x` to `x + w`: rows of a line, a cover, words, a stroke and a triangle.
static void list(const Scene *s, uint32_t c, float x, float y, float w, float h, float at, float tall, int seed) {
    for (int i = (int)(at / tall); (float)i * tall - at < h; i++) {
        float top = y + (float)i * tall - at;
        if (top + tall < y) continue;
        if (i == s->hover) quad(c, x + 4, top, w - 8, tall, 6, 0.2f, 0.5f);
        quad(c, x, top + tall - unit, w, unit, 0, 0.3f, 0.4f);
        int kind = (i * 7 + seed) % 5;
        if (kind == 1) { QuadInst *q = quad(c, x + 60, top + 6, 90, 30, 8, 0.4f, 1.0f); q->border[0] = 1; q->second_ink = (blood_f16x4){ 0.5f16, 0.5f16, 0.5f16, 1.0f16 }; }
        // With grain in it: a shadow and a ramp.
        if (kind == 2) { QuadInst *q = quad(c, x + 60, top + 8, 70, 24, 8, 0.4f, 0.9f); q->shadow = (blood_f16x4){ 6.0f16, 2.0f16, 0.0f16, 0.5f16 }; }
        if (kind == 3) { QuadInst *q = quad(c, x + 60, top + 8, 70, 24, 12, 0.4f, 1.0f); q->kind = 5; q->second_ink = (blood_f16x4){ 0.1f16, 0.6f16, 0.3f16, 1.0f16 }; q->shadow[0] = (_Float16)(i & 1); }
        float side = tall - 10;
        uint32_t round = clip(maxf(x + 8, clips[c].rect[0]), top + 5, side, side, i % 3 == 0 ? side / 2 : 4);
        // One that is partly out of sight can't have two clips, so it goes without.
        if (i % 3 < s->covers && top + 5 >= y && top + 5 + side <= y + h) picture(round, 1 + (uint32_t)(i % 3), x + 8, top + 5, side, i % 4 == 0 ? s->fade : 1.0f);
        char name[40];
        snprintf(name, sizeof name, "Song number %d", i * 13 % 97);
        if (rn < 900) words_at(c, x + 170, top + 10, name);
        strokes[sn++] = (StrokeInst){ .ctrl = { x + w - 60, top + 12, x + w - 50, top + 30 }, .end_w = { x + w - 40, top + 12, 1, 28 }, .arc = { 0, 1 }, .ink = { 0, 0.6f16, 0.2f16, 1 }, .meta = { c, 0, 0, 0 } };
        tris[tn++] = (TriInst){ .a = { x + w - 30, top + 12 }, .b = { x + w - 18, top + 20 }, .c = { x + w - 30, top + 28 }, .ink_a = { 1, 1, 1, 1 }, .ink_b = { 1, 1, 1, 1 }, .ink_c = { 1, 1, 1, 1 }, .meta = { c, 0, 0, 0 } };
    }
}

static void make(const Scene *s) {
    qn = in = sn = tn = rn = cn = wn = 0;
    uint32_t all = clip(0, 0, 0, 0, 0);
    quad(all, 0, 0, s->w, s->h, 0, 0.01f, 1.0f);
    if (s->glow) { QuadInst *q = quad(all, -100, s->h - 260, 500, 400, 0, 0.3f, 0.4f); q->kind = 4; q->shadow[0] = 0.45f16; }
    float px = 210, py = 40, pw = s->w - px - 6, ph = s->h - py - 60;
    QuadInst *page = quad(all, px, py, pw, ph, 12, 0.02f, s->glow == 2 ? 0.8f : 1.0f);
    page->border[0] = 1; page->second_ink = (blood_f16x4){ 0.1f16, 0.1f16, 0.1f16, 1.0f16 };
    uint32_t side = clip(0, py + 30, px - 4, ph - 30, 0), body = clip(px, py, pw, ph, 12);
    list(s, side, 0, py + 30, px - 4, ph - 30, s->side, 38, 2);
    // Soft light at the top of the page, with grain in it, that leaves with the list.
    if (s->list < 200) images[in++] = (ImageInst){ .rect = { px, py - s->list, pw, 204 }, .uv = { 0, 0, 1, 1 }, .image = 4, .flags = slot(body), .tint = { (_Float16)s->fade, (_Float16)s->fade, (_Float16)s->fade, (_Float16)s->fade } };
    list(s, body, px, py, pw, ph, s->list, 49, 0);
    // A heading that stays, and the bar over the list.
    quad(body, px, py, pw, 30, 0, 0.05f, 1.0f);
    words_at(body, px + 20, py + 6, "Title");
    quad(body, px + pw - 10, py + 34 + roundf(s->list / 40), 6, 90, 3, 0.7f, 0.6f);
    if (s->menu) {
        QuadInst *q = quad(all, px + 120, py + 90, 190, 210, 10, 0.06f, s->whole ? 0.95f : 1.0f);
        q->shadow = (blood_f16x4){ 20.0f16, 8.0f16, 0.0f16, 0.5f16 };
        if (s->whole) { q->flags |= UI_FLAG_WHOLE; q->border[3] = (_Float16)s->fade; }
        for (int i = 0; i < 5; i++) words_at(all, px + 134, py + 100 + (float)i * 38, "Add to queue");
    }
    // A song's progress and a level meter: straight lines, of which only a part shows.
    float bar = s->h - 30;
    strokes[sn++] = (StrokeInst){ .ctrl = { px + 40, bar, px + pw / 2, bar }, .end_w = { px + pw - 40, bar, 2.5f, pw - 80 }, .arc = { 0, 0.3f }, .ink = { 0.9f16, 0.9f16, 0.9f16, 1 }, .meta = { all, 0, 1, 0 } };
    for (int i = 0; i < 3; i++) {
        float x = px + 20 + (float)i * 5;
        strokes[sn++] = (StrokeInst){ .ctrl = { x, bar - 6, x, bar }, .end_w = { x, bar + 6, 1, 12 }, .arc = { 0.2f, 0.8f }, .ink = { 0.2f16, 0.8f16, 0.3f16, 1 }, .meta = { all, 0, 1, 0 } };
    }
    // The window under a dialog, dimmed.
    if (s->menu == 2) { quad(all, 0, 0, s->w, s->h, 0, 0, 0.5f); quad(all, 260, 120, 300, 200, 14, 0.1f, 1.0f); words_at(all, 280, 140, "Settings"); }
}

static UiGpu *gpu;
static uint64_t frames, moved_frames, swayed_frames, wrong;

static void show(void) {
    if (!ui_gpu_render_scene(gpu, tris, tn, quads, qn, runs, rn, (const uint8_t *)words, wn, strokes, sn, images, in, clips, cn, 0.0f)) { printf("FAIL no frame\n"); exit(1); }
    frames++;
    if (gpu->rolled) moved_frames++;
    if (gpu->spot_n) swayed_frames++;
    wrong += check_frame(gpu, gpu->bufs[gpu->front].px) != 0;
}

// Lines that show another part of themselves and nothing else, as the level meter's do 30 times a second: the last four
// are straight, a song's progress and the meter.
static void sway(int lines) {
    for (int i = 0; i < lines && sn; i++) {
        StrokeInst *st = &strokes[roll(2) ? sn - 1u - (uint32_t)roll(mini(4, (int)sn)) : (uint32_t)roll((int)sn)];
        if (roll(3) == 0) st->arc[0] = (_Float16)((float)roll(50) / 100.0f - 0.1f);
        st->arc[1] = (_Float16)(0.2f + (float)roll(90) / 100.0f);
    }
    show();
}

static void upload(uint32_t id, int hue) {
    static uint8_t px[192 * 192 * 4];
    for (int i = 0; i < 192 * 192; i++) { px[i * 4] = (uint8_t)(i * hue); px[i * 4 + 1] = (uint8_t)(i / 192 + hue); px[i * 4 + 2] = (uint8_t)(i % 192); px[i * 4 + 3] = id == 2 ? (uint8_t)(128 + i % 128) : 255; }
    ui_gpu_upload_image(gpu, id, px, sizeof px, 192, 192);
}

static void upload_light(void) {
    static uint8_t px[80 * 26 * 4];
    for (int i = 0; i < 80 * 26; i++) { px[i * 4] = 220; px[i * 4 + 1] = (uint8_t)(i % 80 * 3); px[i * 4 + 2] = 90; px[i * 4 + 3] = (uint8_t)((80 - i % 80) * (26 - i / 80) / 18); }
    ui_gpu_upload_image(gpu, 4, px, sizeof px, 80, 26);
}

// `lag` is how many pictures the desktop keeps to itself, so that the one drawn on is that much older.
static void run(const char *what, uint32_t w, uint32_t h, float scale, int lag, int steps) {
    uint64_t before = wrong, moved_before = moved_frames;
    gpu = ui_gpu_create(NULL, w, h, scale);
    if (!gpu) { printf("FAIL no renderer\n"); exit(1); }
    ui_gpu_fit(gpu, (uint32_t)roundf((float)w * scale), (uint32_t)roundf((float)h * scale));
    unit = 1.0f / scale;
    for (uint32_t i = 1; i <= 3; i++) upload(i, (int)i * 3);
    upload_light();
    Scene s = { .w = (float)w, .h = (float)h, .fade = 1.0f, .hover = -1 };
    for (int i = 0; i < steps; i++) {
        float by = (float)(roll(5) == 0 ? roll(3000) : roll(150));
        by = roundf(by * scale) / scale;
        float *at = roll(4) == 0 ? &s.side : &s.list;
        *at = maxf(roundf((*at + (roll(5) < 3 ? by : -by)) * scale) / scale, 0);
        if (roll(12) == 0) s.menu = roll(3);
        if (roll(12) == 0) s.glow = roll(3);
        if (roll(6) == 0) s.hover = (int)(s.list / 49) + roll(10);
        if (roll(8) == 0) s.covers = roll(4);
        if (roll(15) == 0) upload(1 + (uint32_t)roll(3), 1 + roll(9));
        if (roll(15) == 0) s.whole = !s.whole;
        s.fade = s.fade >= 1.0f ? (roll(6) ? 1.0f : 0.1f) : minf(s.fade + 0.15f, 1.0f);
        make(&s);
        show();
        // Now and then a small change with nothing scrolled, a few lines that sway, or a rest.
        if (roll(5) == 0) { s.hover = (int)(s.list / 49) + roll(10); make(&s); show(); }
        if (roll(4) == 0) for (int k = roll(4); k >= 0; k--) sway(1 + roll(roll(8) ? 3 : 30));
        if (roll(60) == 0) ui_gpu_rest(gpu, roll(2));
        // The desktop lets go of the oldest one.
        gpu->bufs[gpu->front].busy = lag > 0;
        int kept = 0;
        for (int k = 0; k < MAX_BUFS; k++) kept += gpu->bufs[k].busy;
        for (int k = 1; k <= MAX_BUFS && kept > lag; k++) { SoftBuf *b = &gpu->bufs[(gpu->front + k) % MAX_BUFS]; if (b->busy) { b->busy = false; kept--; } }
    }
    printf("%-34s %4d steps, %4llu frames moved, %llu wrong\n", what, steps, (unsigned long long)(moved_frames - moved_before), (unsigned long long)(wrong - before));
    ui_gpu_destroy(gpu);
}

// `half` 1 and 2 are run side by side by scripts/tests/scroll.
int main(int argc, char **argv) {
    int half = argc > 1 ? atoi(argv[1]) : 0;
    if (argc > 2) dice = (uint32_t)atoi(argv[2]);
    if (half != 2) {
        run("one picture", 1120, 740, 1.0f, 0, 300);
        run("twice the pixels, two in turn", 900, 600, 2.0f, 1, 120);
    }
    if (half != 1) {
        run("two pictures in turn", 1120, 740, 1.0f, 1, 250);
        run("three pictures in turn", 1120, 740, 1.0f, 2, 200);
        run("a small window", 700, 440, 1.0f, 1, 250);
    }
    uint64_t can = moved_frames;
    if (half != 1) run("110%, where nothing is moved", 1000, 680, 1.1f, 1, 100);
    // A window whose lines keep swaying, as while music plays, rests ten seconds after the last frame that changed more.
    gpu = ui_gpu_create(NULL, 700, 440, 1.0f);
    for (uint32_t i = 1; i <= 3; i++) upload(i, (int)i * 3);
    upload_light();
    Scene still = { .w = 700, .h = 440, .fade = 1, .hover = -1 };
    make(&still); show();
    gpu->drawn_ns -= REST_AFTER_NS + 1u;
    uint64_t swayed_before = swayed_frames;
    for (int i = 0; i < 20; i++) sway(3);
    uint64_t only = swayed_frames - swayed_before;
    bool rests = ui_gpu_rest_due(gpu, false) == 0, kept = only >= 18;
    ui_gpu_rest(gpu, false);
    for (int i = 0; i < 5; i++) sway(3);
    bool stays = gpu->resting && ui_gpu_rest_due(gpu, false) == -1;
    still.hover = 2; make(&still); show();
    bool wakes = !gpu->resting && ui_gpu_rest_due(gpu, false) > 0;
    ui_gpu_destroy(gpu);
    if (!rests || !kept || !stays || !wakes) {
        printf("FAIL: swaying lines: due to rest %d, %llu of 20 frames only swayed, stays at rest %d, wakes for more %d\n", rests, (unsigned long long)only, stays, wakes);
        return 1;
    }
    if (half != 1) printf("%-34s rests, and wakes for more\n", "lines that keep swaying");
    // Boxes that pulse and lie over each other, large enough that helpers draw them: no two may draw the same pixels at once.
    gpu = ui_gpu_create(NULL, 900, 600, 1.0f);
    qn = in = sn = tn = rn = cn = wn = 0;
    uint32_t all = clip(0, 0, 0, 0, 0);
    quad(all, 0, 0, 900, 600, 0, 0.01f, 1.0f);
    for (int i = 0; i < 2; i++) {
        QuadInst *q = quad(all, 100 + (float)i * 10, 100 + (float)i * 10, 500, 350, 0, 0.5f, 0.5f);
        q->flags |= UI_FLAG_PULSE;
        q->second_ink = (blood_f16x4){ 0.1f16, 0.4f16, 0.2f16, 0 };
        q->shadow = (blood_f16x4){ 0.4f16, 0.1f16, 0.3f16, 0 };
    }
    uint64_t steady = wrong, pulsed = swayed_frames;
    for (int i = 0; i < 100; i++) {
        for (uint32_t k = 1; k < qn; k++) quads[k].border[3] = (_Float16)((float)(i % 20) / 20.0f);
        show();
    }
    pulsed = swayed_frames - pulsed;
    ui_gpu_destroy(gpu);
    if (wrong != steady || pulsed < 90) { printf("FAIL: pulsing boxes over each other: %llu of 100 frames wrong, %llu only pulsed\n", (unsigned long long)(wrong - steady), (unsigned long long)pulsed); return 1; }
    // That it would be seen if a row were moved wrongly.
    gpu = ui_gpu_create(NULL, 700, 440, 1.0f);
    Scene s = { .w = 700, .h = 440, .fade = 1, .hover = -1 };
    make(&s); show();
    // Letters are part of what is compared: without them the picture is another one.
    size_t size = 700 * 440 * sizeof(uint32_t);
    uint32_t *lettered = malloc(size);
    if (!lettered) return 1;
    memcpy(lettered, gpu->bufs[gpu->front].px, size);
    rn = 0;
    show();
    bool letters = memcmp(lettered, gpu->bufs[gpu->front].px, size) != 0;
    free(lettered);
    if (!letters) { printf("FAIL: no letters were drawn\n"); return 1; }
    uint64_t before = wrong;
    gpu->bufs[gpu->front].px[700 * 200 + 300] ^= 1u;
    fprintf(stderr, "one wrong pixel, made on purpose: ");
    bool seen = check_frame(gpu, gpu->bufs[gpu->front].px) == 1;
    ui_gpu_destroy(gpu);
    if (before || !seen || can < 80 || swayed_frames < 40) { printf("FAIL: %llu frames wrong, %llu moved, a wrong pixel %s\n", (unsigned long long)before, (unsigned long long)can, seen ? "seen" : "missed"); return 1; }
    printf("scroll ok: %llu frames, %llu of them moved, %llu only swayed\n", (unsigned long long)frames, (unsigned long long)moved_frames, (unsigned long long)swayed_frames);
    return 0;
}
