// See faces_linux.h; text_linux.c includes this at its end. A face keeps one FreeType size for each size asked
// of it and switches between them; HarfBuzz's font follows the size that is set, as hb_ft_font_create leaves
// a font made at that size.
#include <fcntl.h>
#include <pthread.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <unistd.h>
#include FT_SIZES_H
#include <hb-ft.h>

// Sizes one face keeps ready. A window has a handful, more after its zoom has changed.
#define FACE_SIZE_CAP 16

typedef struct {
    FT_Size  size;
    uint32_t px_q4;
    bool     fixed;
    uint64_t used;
} FaceSize;

typedef struct Face {
    UiFace       pub;
    struct Face *next;
    char        *path;
    int          index;
    uint32_t     refs;
    void        *map; // the file, mapped read-only by us, so that ui_faces_rest may drop its pages
    size_t       map_size;
    int          now; // which of 'sizes' is set, or -1
    FaceSize     sizes[FACE_SIZE_CAP];
} Face;

static pthread_mutex_t g_faces_mu = PTHREAD_MUTEX_INITIALIZER;
static FT_Library      g_faces_ft;
static Face           *g_faces;
static uint64_t        g_faces_clock;

void ui_faces_lock(void) { pthread_mutex_lock(&g_faces_mu); }
void ui_faces_unlock(void) { pthread_mutex_unlock(&g_faces_mu); }

UiFace *ui_face_open(const char *path, int index) {
    if (!path) return NULL;
    for (Face *f = g_faces; f; f = f->next) {
        if (f->index == index && strcmp(f->path, path) == 0) { f->refs++; return &f->pub; }
    }
    if (!g_faces_ft && FT_Init_FreeType(&g_faces_ft) != 0) { g_faces_ft = NULL; return NULL; }
    Face *f = calloc(1, sizeof *f);
    if (!f) return NULL;
    f->path = strdup(path);
    int fd = open(path, O_RDONLY | O_CLOEXEC);
    struct stat st;
    f->map = MAP_FAILED;
    if (fd >= 0 && fstat(fd, &st) == 0 && st.st_size > 0) {
        f->map_size = (size_t)st.st_size;
        f->map = mmap(NULL, f->map_size, PROT_READ, MAP_PRIVATE, fd, 0);
    }
    if (fd >= 0) close(fd);
    if (!f->path || f->map == MAP_FAILED || FT_New_Memory_Face(g_faces_ft, f->map, (FT_Long)f->map_size, index, &f->pub.ft) != 0) {
        if (f->map != MAP_FAILED) munmap(f->map, f->map_size);
        free(f->path); free(f);
        return NULL;
    }
    f->index = index; f->refs = 1u; f->now = -1;
    // The size every face is born with serves as the first.
    f->sizes[0].size = f->pub.ft->size;
    f->next = g_faces; g_faces = f;
    return &f->pub;
}

void ui_face_close(UiFace *pub) {
    Face *f = (Face *)pub;
    if (!f || --f->refs > 0u) return;
    for (Face **at = &g_faces; *at; at = &(*at)->next) {
        if (*at == f) { *at = f->next; break; }
    }
    if (f->pub.hb) hb_font_destroy(f->pub.hb);
    FT_Done_Face(f->pub.ft);
    munmap(f->map, f->map_size);
    free(f->path); free(f);
}

void ui_faces_rest(void) {
    pthread_mutex_lock(&g_faces_mu);
    for (Face *f = g_faces; f; f = f->next) madvise(f->map, f->map_size, MADV_DONTNEED);
    pthread_mutex_unlock(&g_faces_mu);
}

static bool face_set_size(FT_Face ft, uint32_t px_q4, bool nearest_fixed, bool *fixed) {
    *fixed = false;
    if (FT_Set_Char_Size(ft, 0, (FT_F26Dot6)(px_q4 * 16u), 72, 72) == 0) return true;
    if (!nearest_fixed || ft->num_fixed_sizes <= 0 || !ft->available_sizes) return false;
    int best = 0;
    double want_px = (double)px_q4 * 0.25, best_diff = fabs((double)ft->available_sizes[0].height - want_px);
    for (int i = 1; i < ft->num_fixed_sizes; i++) {
        double d = fabs((double)ft->available_sizes[i].height - want_px);
        if (d < best_diff) { best_diff = d; best = i; }
    }
    *fixed = true;
    return FT_Select_Size(ft, best) == 0;
}

bool ui_face_size(UiFace *pub, uint32_t px_q4, bool nearest_fixed) {
    Face *f = (Face *)pub;
    if (!f || px_q4 == 0u) return false;
    int at = -1, empty = -1, oldest = 0;
    for (int i = 0; i < FACE_SIZE_CAP && at < 0; i++) {
        const FaceSize *s = &f->sizes[i];
        if (s->px_q4 == px_q4) at = i;
        else if (s->px_q4 == 0u) { if (empty < 0) empty = i; }
        else if (f->sizes[oldest].px_q4 == 0u || s->used < f->sizes[oldest].used) oldest = i;
    }
    if (at >= 0) {
        FaceSize *s = &f->sizes[at];
        if (s->fixed && !nearest_fixed) return false;
        s->used = ++g_faces_clock;
        if (f->now == at) return f->pub.hb != NULL;
        f->now = -1;
        if (FT_Activate_Size(s->size) != 0) return false;
    } else {
        // In an empty place, or that of the size unused longest.
        at = empty >= 0 ? empty : oldest;
        FaceSize *s = &f->sizes[at];
        f->now = -1;
        s->px_q4 = 0u;
        if (!s->size && FT_New_Size(f->pub.ft, &s->size) != 0) { s->size = NULL; return false; }
        if (FT_Activate_Size(s->size) != 0 || !face_set_size(f->pub.ft, px_q4, nearest_fixed, &s->fixed)) return false;
        s->px_q4 = px_q4; s->used = ++g_faces_clock;
    }
    f->now = at;
    if (f->pub.hb) hb_ft_font_changed(f->pub.hb);
    else f->pub.hb = hb_ft_font_create_referenced(f->pub.ft);
    return f->pub.hb != NULL;
}
