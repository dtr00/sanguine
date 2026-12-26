// Letters the window's own faces lack, for the drawing (text_linux.c) and the measuring
// (wgpu_linux.c) of text, so that both always agree. One set of borrowed faces serves the program.
#pragma once
#include "ui_linux.h"
#if UI_LINUX_HAS_TEXT
#include <hb.h>

// The glyph drawn for a letter no face on this computer has: an outlined box.
#define UI_BOX_GLYPH 0xFFFFFFu
// The most bytes of one line that are laid out letter by letter.
#define UI_LETTERS_MAX 4096u

// One shaped glyph, in the order it is drawn. 'cluster' is the byte its letter starts at, 'font' the
// face it comes from: 0 the window's own, otherwise a borrowed one. Lengths are in pixels.
typedef struct {
    uint32_t gid;
    uint32_t cluster;
    float    adv, dx, dy;
    uint32_t font;
} UiShaped;

// One glyph's picture: coverage, or premultiplied BGRA when 'color'. The caller frees 'px'.
typedef struct {
    uint8_t *px;
    uint32_t w, h;
    int32_t  left, top;
    bool     color;
} UiLetterPicture;

// Fontconfig's rules and its list of this computer's fonts take 0.7 MB loaded, and are read only when a face is
// first looked for. Whoever looks does it between ui_fonts_begin, which loads them (10 ms) and is false when
// there is no Fontconfig, and ui_fonts_end, and keeps none of its patterns or sets: FcFini wants them all back.
// ui_fonts_rest unloads them until somebody looks again.
bool ui_fonts_begin(void);
void ui_fonts_end(void);
void ui_fonts_rest(void);

// Whether 's' may need another face or another order. It can also need one when this says no: then
// shaping it with the window's own face answers glyph 0 somewhere.
bool ui_letters_needed(const uint8_t *s, uint32_t len);
// Shapes one line, borrowing faces for what 'own' lacks. Answers how many glyphs, of which at most
// 'cap' are written, and their whole width. px_q4 is the size in quarter pixels.
uint32_t ui_letters_shape(hb_font_t *own, uint32_t px_q4, const uint8_t *s, uint32_t len, UiShaped *out, uint32_t cap, float *width_px);
// Where the text cursor stands at each of 'n' rising bytes 'stops', in pixels from the line's left edge.
bool ui_letters_cursor(hb_font_t *own, uint32_t px_q4, const uint8_t *s, uint32_t len, const uint64_t *stops, uint64_t n, float *out);
// Lets go of what a resting window doesn't need: the borrowed faces' FreeType faces, about 1 MB each for a CJK
// one, opened again by the next glyph not drawn yet, and the pages of their files read so far, which come back
// from the file as they are read again.
void ui_letters_rest(void);
// Draws a borrowed face's glyph, moved right by 'subbin' quarter pixels.
bool ui_letters_draw(uint32_t font, uint32_t px_q4, uint32_t gid, uint32_t subbin, UiLetterPicture *out);
#endif
