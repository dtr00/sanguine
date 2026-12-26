// Drawing on several threads, for soft_raster.inc, which includes this.
// A frame that draws much, as covers fading in while a page of them scrolls, is shared out block by block to a
// few threads besides the window's own. Every block is drawn by the same call as on one thread, into pixels of its
// own, so the picture is the same. Between par_begin and par_end, raster_rect notes what to draw instead.
#define PAR_HELPERS 3
// Below this many pixels, waking the others takes longer than it saves.
#define PAR_LEAST   (BLOCK * BLOCK * 4)
typedef struct { int x0, y0, x1, y1; } ParJob;
static struct {
    pthread_mutex_t mu;
    pthread_cond_t  go, done;
    int             helpers, busy;  // started, and still drawing this round
    bool            leave;          // the helpers are to end (par_rest)
    uint64_t        round;
    UiGpu          *g;
    uint32_t       *fb;
    ParJob         *jobs;
    uint32_t        job_n, job_cap;
    atomic_uint     next;
    bool            noting;
    ParJob         *rects;
    uint32_t        rect_n, rect_cap;
    uint64_t        rect_px;
    ParJob         *own, *shades;  // blocks the window's own thread draws, and where soft shadows are
    uint32_t        own_n, own_cap, shade_n, shade_cap;
} par = { .mu = PTHREAD_MUTEX_INITIALIZER, .go = PTHREAD_COND_INITIALIZER, .done = PTHREAD_COND_INITIALIZER };

static bool par_push(ParJob **v, uint32_t *n, uint32_t *cap, ParJob j) {
    if (*n == *cap) {
        uint32_t c = *cap ? *cap * 2u : 64u;
        ParJob *m = realloc(*v, (size_t)c * sizeof(ParJob));
        if (!m) return false;
        *v = m; *cap = c;
    }
    (*v)[(*n)++] = j;
    return true;
}
static void par_draw(void) {
    for (uint32_t i; (i = atomic_fetch_add(&par.next, 1u)) < par.job_n;) {
        ParJob j = par.jobs[i];
        raster_rect(par.g, par.fb, j.x0, j.y0, j.x1, j.y1);
    }
}
// `arg` is the round under way when it was started: it joins those after.
static void *par_helper(void *arg) {
    uint64_t seen = (uint64_t)(uintptr_t)arg;
    pthread_mutex_lock(&par.mu);
    for (;;) {
        while (par.round == seen && !par.leave) pthread_cond_wait(&par.go, &par.mu);
        if (par.leave) break;
        seen = par.round;
        pthread_mutex_unlock(&par.mu);
        par_draw();
        pthread_mutex_lock(&par.mu);
        if (--par.busy == 0) pthread_cond_signal(&par.done);
    }
    par.helpers--;
    pthread_cond_signal(&par.done);
    pthread_mutex_unlock(&par.mu);
    return NULL;
}
static bool par_tried;
static void par_start(void) {
    if (par_tried) return;
    par_tried = true;
    long cpus = sysconf(_SC_NPROCESSORS_ONLN);
    int want = cpus > 1 ? mini((int)cpus - 1, PAR_HELPERS) : 0;
    pthread_attr_t at;
    if (pthread_attr_init(&at)) return;
    pthread_attr_setstacksize(&at, 256u * 1024u);
    for (int i = 0; i < want; i++) {
        pthread_t t;
        if (pthread_create(&t, &at, par_helper, (void *)(uintptr_t)par.round)) break;
        pthread_setname_np(t, "ui-draw");
        pthread_detach(t);
        par.helpers++;
    }
    pthread_attr_destroy(&at);
}
// A soft shadow is kept as it is drawn (shadow_map), which one thread at a time may do: the window's own draws the
// blocks one reaches into. Answers false when there is no room to note them.
static bool par_find_shades(const UiGpu *g) {
    par.shade_n = 0;
    for (uint32_t i = 0; i < g->cmd_n; i++) {
        const Cmd *c = &g->cmds[i];
        if (c->type != C_QUAD) continue;
        const QuadInst *q = &g->quads[c->ix];
        if (!(q->kind == 0u && (float)q->shadow[0] > 0.01f && (float)q->shadow[3] > 0.001f)) continue;
        if (!par_push(&par.shades, &par.shade_n, &par.shade_cap, (ParJob){ c->x0, c->y0, c->x1, c->y1 })) return false;
    }
    return true;
}
static bool par_shaded(ParJob b) {
    for (uint32_t i = 0; i < par.shade_n; i++) {
        const ParJob *c = &par.shades[i];
        if (c->x0 < b.x1 && c->x1 > b.x0 && c->y0 < b.y1 && c->y1 > b.y0) return true;
    }
    return false;
}
static void par_begin(UiGpu *g) {
    par.noting = !g->layer_n;
    par.rect_n = 0;
    par.rect_px = 0;
}
static void par_end(UiGpu *g, uint32_t *fb) {
    if (!par.noting) return;
    par.noting = false;
    if (par.rect_px >= PAR_LEAST) par_start();
    bool shared = par.helpers > 0 && par.rect_px >= PAR_LEAST && par_find_shades(g);
    par.job_n = par.own_n = 0;
    // The blocks raster_blocks would draw, one after the other. Alone, a block looks through every part for
    // those in it, where raster_blocks looks through those in its row: the same parts, in the same order.
    for (uint32_t i = 0; shared && i < par.rect_n; i++) {
        ParJob r = par.rects[i];
        for (int y = r.y0; y < r.y1; y += BLOCK) for (int x = r.x0; shared && x < r.x1; x += BLOCK) {
            ParJob b = { x, y, mini(x + BLOCK, r.x1), mini(y + BLOCK, r.y1) };
            shared = par_shaded(b) ? par_push(&par.own, &par.own_n, &par.own_cap, b) : par_push(&par.jobs, &par.job_n, &par.job_cap, b);
        }
    }
    if (!shared) {
        for (uint32_t i = 0; i < par.rect_n; i++) raster_rect(g, fb, par.rects[i].x0, par.rects[i].y0, par.rects[i].x1, par.rects[i].y1);
        return;
    }
    pthread_mutex_lock(&par.mu);
    par.g = g;
    par.fb = fb;
    atomic_store(&par.next, 0u);
    par.busy = par.helpers;
    par.round++;
    pthread_cond_broadcast(&par.go);
    pthread_mutex_unlock(&par.mu);
    for (uint32_t i = 0; i < par.own_n; i++) {
        ParJob b = par.own[i];
        raster_rect(g, fb, b.x0, b.y0, b.x1, b.y1);
    }
    par_draw();
    pthread_mutex_lock(&par.mu);
    while (par.busy > 0) pthread_cond_wait(&par.done, &par.mu);
    pthread_mutex_unlock(&par.mu);
}

// A window at rest lets its helpers go, and what they were given: the next frame that draws much starts them again.
static void par_rest(void) {
    pthread_mutex_lock(&par.mu);
    par.leave = true;
    pthread_cond_broadcast(&par.go);
    while (par.helpers > 0) pthread_cond_wait(&par.done, &par.mu);
    par.leave = false;
    par_tried = false;
    pthread_mutex_unlock(&par.mu);
    free(par.jobs); free(par.rects); free(par.own); free(par.shades);
    par.jobs = par.rects = par.own = par.shades = NULL;
    par.job_n = par.job_cap = par.rect_n = par.rect_cap = par.own_n = par.own_cap = par.shade_n = par.shade_cap = 0;
}
