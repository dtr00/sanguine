// What a renderer on the processor keeps, for every system that draws this way: soft_raster.inc draws it, and soft_scene.inc
// turns a frame into what is to be drawn. A host (linux/soft_linux.inc, win/soft_win.c) first defines SoftHost, what
// else it keeps, and shows the pictures.
// The window is split into tiles. Each tile keeps a fingerprint of everything drawn on it, so a
// frame redraws only the tiles whose fingerprint changed: a clock tick costs one small patch.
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
    void     *wl;       // Wayland's wl_buffer, NULL on other hosts
    uint32_t *px;
    uint64_t *hash;
    size_t    size;
    uint32_t  w, h, idle;
    bool      busy, used;
    Roll      roll;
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
    SoftHost             os;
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
    uint64_t             drawn_ns;   // when it last drew something new, or was made
    Roll                 roll_spare;
    bool                 rolled;        // the last frame moved what had scrolled
    bool                 resting, away; // see ui_gpu_rest
};
