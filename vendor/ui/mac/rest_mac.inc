// The layer that shows Metal's frames, and how a window rests without it, for metal_mac.m. A CAMetalLayer keeps three pictures of
// the window for as long as it lives, 47 MB for one of 1248 by 820 points on a Retina screen, and lets go of them only when it
// is let go itself. So it is there only while the window draws: at rest the view's own layer shows its last picture.

// A window that has shown nothing new for this long rests, and one in which nothing has moved is calm.
#define REST_AFTER_NS 10000000000uLL
// This many frames in a row, each this close to the last, are a movement. Playing music draws fewer: the level meter, the
// song's progress and its clock, of which two may come close together.
#define LIVELY_NS     25000000uLL
#define LIVELY_FRAMES 3u
// While the window's size changes, its pictures grow in steps of this many pixels. Each new size takes new ones:
// without the steps, one drag took up to 635 MB.
#define SIZE_STEP     256u
#define SIZED_NS      500000000uLL

// How many pixels the window has.
void ui_metal_window_px(UiMetal *m, uint32_t w, uint32_t h) {
    if (!m || !w || !h || (m->px_w == w && m->px_h == h)) return;
    if (m->on_screen) m->sized_ns = now_ns(m);
    m->px_w = w;
    m->px_h = h;
}

static void set_calm(UiMetal *m, bool calm) {
    m->calm = calm;
    m->layer.maximumDrawableCount = calm ? 2 : 3;
}

static void set_up_layer(UiMetal *m) {
    m->layer.device = m->device;
    m->layer.pixelFormat = MTLPixelFormatBGRA8Unorm_sRGB;
    // Framebuffer-only until a frame first frosts: the blur reads the drawable, and a drawable
    // still framebuffer-only skips its frost (ui_metal_render) rather than fault.
    m->layer.framebufferOnly = YES;
    m->layer.opaque = NO;
    // Tag sRGB consistently with srgb_to_lin, shell_mac.m content_bg, uploaded sRGB images,
    // and Linux wgpu so WindowServer performs the exact sRGB -> display gamut transform.
    CGColorSpaceRef srgb = CGColorSpaceCreateWithName(kCGColorSpaceSRGB);
    if (srgb) { m->layer.colorspace = srgb; CGColorSpaceRelease(srgb); }
    // Three pictures, to match RING_COUNT for stall-free 120 Hz ProMotion triple buffering.
    set_calm(m, false);
}

// Makes the layer if there is none, and sees to its size. False when it can't be had.
static bool wake_layer(UiMetal *m, bool exact) {
    if (!m->layer) {
        if (m->layer_fn) m->layer = (__bridge CAMetalLayer *)m->layer_fn(m->layer_ctx, true);
        if (!m->layer) return false;
        set_up_layer(m);
    }
    uint32_t w = m->px_w, h = m->px_h;
    if (!exact && m->sized_ns && now_ns(m) - m->sized_ns < SIZED_NS) {
        w = (w + SIZE_STEP - 1u) / SIZE_STEP * SIZE_STEP;
        h = (h + SIZE_STEP - 1u) / SIZE_STEP * SIZE_STEP;
    }
    CGSize size = CGSizeMake(w, h);
    if (!CGSizeEqualToSize(m->layer.drawableSize, size)) m->layer.drawableSize = size;
    return true;
}

static void drop_layer(UiMetal *m) {
    if (m->layer && m->layer_fn) (void)m->layer_fn(m->layer_ctx, false);
    m->layer = nil;
    m->on_screen = nil;
}

static void note_shown(UiMetal *m, id<MTLTexture> picture) {
    uint64_t now = now_ns(m);
    m->on_screen = picture;
    // The one from while the window rested is under the layer now.
    if (m->base.contents) {
        [CATransaction begin];
        [CATransaction setDisableActions:YES];
        m->base.contents = nil;
        [CATransaction commit];
    }
    m->close_frames = now - m->drawn_ns < LIVELY_NS ? m->close_frames + 1u : 0u;
    if (m->close_frames >= LIVELY_FRAMES) {
        m->lively_ns = now;
        if (m->calm) set_calm(m, false);
    }
    m->drawn_ns = now;
}

// Whether the picture on screen is still one of the larger ones from while the window's size changed.
static bool oversized(const UiMetal *m) {
    return m->sized_ns && m->on_screen && (m->on_screen.width != m->px_w || m->on_screen.height != m->px_h);
}

// How long, in milliseconds, until ui_metal_rest should be called if nothing moves: 0 when it is time, -1 when there is
// nothing more to put away. A window nobody sees gets no further than calm: a frame handed over as it left the screen is
// never shown, and a layer taken away while it waits for that stays in memory, with its pictures, for good.
int ui_metal_rest_due(const UiMetal *m, bool unseen) {
    if (!m || !m->layer_fn || !m->on_screen || (unseen && m->calm)) return -1;
    uint64_t now = now_ns(m), at = (m->calm ? m->drawn_ns : m->lively_ns) + REST_AFTER_NS;
    if (!unseen && oversized(m)) at = m->sized_ns + SIZED_NS;
    return now >= at ? 0 : (int)((at - now) / 1000000uLL) + 1;
}

// Forgets the shaped lines of earlier pages: all but the last few hundred that were asked for.
#define LABELS_AT_REST 512u
static void rest_labels(UiMetal *m) {
    for (uint32_t s = 0; s < LABEL_SETS; s++) {
        uint32_t kept = 0;
        for (uint32_t i = 0; i < LABEL_WAYS; i++) {
            Label *l = &m->labels[s][i];
            if (l->line && l->used + LABELS_AT_REST >= m->label_clock) {
                // The first empty place ends a search.
                if (kept != i) { m->labels[s][kept] = *l; *l = (Label){ 0 }; }
                kept++;
                continue;
            }
            if (l->line) CFRelease(l->line);
            if (l->trunc) CFRelease(l->trunc);
            free(l->bytes);
            *l = (Label){ 0 };
        }
    }
}

// The window can be seen again: whatever moves next has all the pictures it may need.
void ui_metal_seen(UiMetal *m) {
    if (!m || !m->on_screen) return;
    m->lively_ns = now_ns(m);
    if (m->calm) set_calm(m, false);
}

// Puts away what comes back when it is needed. First a window gets calm, which may be playing music, and keeps two pictures.
// Then one that can be seen and shows nothing new keeps only the last. One nobody sees stays calm (ui_metal_rest_due). True
// asks for a frame, for a picture of the window's own size.
bool ui_metal_rest(UiMetal *m) {
    if (oversized(m)) { m->sized_ns = 0uLL; return true; }
    // The event loop has no pool here, and what lands in none would hold the layer and its pictures for good.
    @autoreleasepool {
        if (!m->calm) set_calm(m, true);
        else {
            [CATransaction begin];
            [CATransaction setDisableActions:YES];
            m->base.contents = (__bridge id)m->on_screen.iosurface;
            drop_layer(m);
            [CATransaction commit];
            [CATransaction flush];
        }
        m->blur_tex_a = m->blur_tex_b = nil;
        m->blur_w = m->blur_h = 0u;
        for (uint32_t i = 0; i < RING_COUNT; i++) m->icon_stage[i] = m->glyph_stage[i] = nil;
        rest_labels(m);
        // Metal gives pictures back when the chip is next asked for something, once the desktop has let go of them, too. That
        // takes it a moment, and longer for a minimized window.
        id<MTLCommandQueue> queue = m->queue;
        for (int64_t ms = 300; ms < 6000; ms *= 4)
            dispatch_after(dispatch_time(DISPATCH_TIME_NOW, ms * 1000000), dispatch_get_main_queue(), ^{ @autoreleasepool { [[queue commandBuffer] commit]; } });
        // Freed blocks lie scattered over the heap, which keeps their pages.
        (void)malloc_zone_pressure_relief(NULL, 0);
    }
    return false;
}
