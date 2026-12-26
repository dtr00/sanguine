// The window's own font files (faces_linux.inc), each open once for every size, for the drawing (text_linux.c)
// and the measuring (wgpu_linux.c) of text alike. A face at each size it is asked for, and again for measuring,
// cost about 100 KB each: FreeType's tables and hinter, HarfBuzz's shaping tables.
#pragma once
#include "ui_linux.h"
#if UI_LINUX_HAS_TEXT
#include <ft2build.h>
#include FT_FREETYPE_H
#include <hb.h>

// 'ft' and 'hb' are at the size ui_face_size last set, and nobody else's: hold ui_faces_lock from
// setting the size to the last use of either.
typedef struct UiFace {
    FT_Face    ft;
    hb_font_t *hb;
} UiFace;

void    ui_faces_lock(void);
void    ui_faces_unlock(void);
// Drops the pages read of every open face's file, about 0.5 MB for Inter's three; they come back from the file as
// they are read again. Takes the lock itself.
void    ui_faces_rest(void);
// Every call below needs the lock held.
// The face 'index' of the file at 'path', or NULL when FreeType can't open it. Closed by as many ui_face_close.
UiFace *ui_face_open(const char *path, int index);
void    ui_face_close(UiFace *f);
// Sets the size, in quarter pixels. With 'nearest_fixed' a face of ready-made pictures takes its nearest size.
bool    ui_face_size(UiFace *f, uint32_t px_q4, bool nearest_fixed);
#endif
