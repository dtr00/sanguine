// Checks vendor/ui/linux/letters_linux.c. Run with scripts/tests/letters. A script whose font isn't
// installed is skipped, except in the second run, where every one must show boxes.
#include "../../vendor/ui/linux/letters_linux.c"
#include <stdio.h>

static hb_font_t *inter;
static int failed;
static UiShaped out[UI_LETTERS_MAX];

static void check(bool ok, const char *what, const char *text) {
    if (!ok) failed++;
    if (!ok) printf("FAIL %s: %s\n", what, text);
}

static uint32_t shape(const char *s, float *w) { return ui_letters_shape(inter, 56, (const uint8_t *)s, (uint32_t)strlen(s), out, UI_LETTERS_MAX, w); }

// How often the file at 'path' is mapped into this program.
static uint32_t mappings(const char *path) {
    char real[4096], line[8192];
    uint32_t n = 0;
    FILE *maps = realpath(path, real) ? fopen("/proc/self/maps", "r") : NULL;
    while (maps && fgets(line, sizeof line, maps)) {
        size_t len = strlen(line), want = strlen(real);
        if (len > want && line[len - 1] == '\n' && strncmp(line + len - 1 - want, real, want) == 0) n++;
    }
    if (maps) fclose(maps);
    return n;
}

static bool same_picture(const UiLetterPicture *a, const UiLetterPicture *b) {
    return a->w == b->w && a->h == b->h && a->left == b->left && a->top == b->top && a->color == b->color &&
           memcmp(a->px, b->px, (size_t)a->w * a->h * (a->color ? 4u : 1u)) == 0;
}

static uint32_t boxes(uint32_t n) {
    uint32_t b = 0;
    for (uint32_t i = 0; i < n; i++) b += out[i].gid == UI_BOX_GLYPH;
    return b;
}

static void language(const char *s, uint32_t want) {
    check(line_language(cut_letters((const uint8_t *)s, (uint32_t)strlen(s))) == want, "language", s);
}

// The order the letters are drawn in, by the byte each starts at.
static void order(const char *s, const char *want) {
    char got[256] = "";
    float w;
    uint32_t n = shape(s, &w);
    for (uint32_t i = 0; i < n; i++) snprintf(got + strlen(got), sizeof got - strlen(got), i ? " %u" : "%u", out[i].cluster);
    check(strcmp(got, want) == 0, "order", s);
    if (strcmp(got, want) != 0) printf("     got %s\n     not %s\n", got, want);
}

int main(int argc, char **argv) {
    if (argc < 2) return 2;
    bool hidden = argc > 2;
    hb_blob_t *blob = hb_blob_create_from_file_or_fail(argv[1]);
    if (!blob || !FcInit()) return 2;
    inter = hb_font_create(hb_face_create(blob, 0));
    hb_font_set_scale(inter, 56 * 16, 56 * 16);
    unsetenv("LC_ALL"); unsetenv("LC_CTYPE"); setenv("LANG", "en_US.UTF-8", 1);

    check(!ui_letters_needed((const uint8_t *)"Beyonc\xc3\xa9 \xe2\x80\x93 \xe2\x80\x9cHalo\xe2\x80\x9d\xe2\x80\xa6", 28), "plain text needs nothing", "Beyonce");
    const char *own[] = { "Τα παιδιά", "Группа крови", "Lạc trôi", "La\u0323c tro\u0302i" };
    float w;
    for (size_t i = 0; i < 4; i++) {
        uint32_t n = shape(own[i], &w);
        for (uint32_t k = 0; k < n; k++) check(out[k].font == 0u && out[k].gid != 0u && out[k].gid != UI_BOX_GLYPH, "Inter has it", own[i]);
    }
    check(g_found_n == 0u && g_open[0].font == 0u, "no face opened yet", "");

    language("夜に駆ける", KIND_JA); language("봄날", KIND_KO); language("사랑 愛", KIND_KO);
    language("后来的我们", KIND_ZH_CN); language("聽媽媽的話", KIND_ZH_TW); language("桜坂", KIND_JA); language("月光", KIND_ZH_CN);
    setenv("LANG", "ja_JP.UTF-8", 1); language("月光", KIND_JA); language("后来的我们", KIND_ZH_CN);
    setenv("LANG", "zh_TW.UTF-8", 1); language("月光", KIND_ZH_TW);
    setenv("LANG", "en_US.UTF-8", 1);

    // An accent, a skin color, a flag's two halves and a joined family stay with their letter.
    const struct { const char *s; uint32_t n; } whole[] = { { "e\u0301", 1 }, { "👍🏽", 1 }, { "🇯🇵🇰🇷", 2 }, { "👩‍👩‍👧‍👦", 1 }, { "❤️a", 2 }, { "กี่", 1 }, { "हि", 1 }, { "1️⃣", 1 } };
    for (size_t i = 0; i < sizeof whole / sizeof *whole; i++)
        check(cut_letters((const uint8_t *)whole[i].s, (uint32_t)strlen(whole[i].s)) == whole[i].n, "whole letters", whole[i].s);

    const char *songs[] = {
        "夜に駆ける", "봄날", "后来的我们", "聽媽媽的話", "حبيبي يا نور العين", "ירושלים של זהב", "तुम ही हो", "ก้อนหินก้อนนั้น", "கண்ணான கண்ணே",
        "სულიკო", "Սարի սիրուն յար", "ትዝታ", "🌴👩‍👩‍👧‍👦🇯🇵👍🏽❤️",
    };
    uint32_t shown = 0, songs_n = sizeof songs / sizeof *songs;
    for (uint32_t i = 0; i < songs_n; i++) {
        uint32_t n = shape(songs[i], &w), b = boxes(n);
        check(n > 0u && w > 0.0f, "something shows", songs[i]);
        float sum = 0.0f;
        for (uint32_t k = 0; k < n; k++) sum += out[k].adv;
        check(fabsf(sum - w) < 0.01f, "width", songs[i]);
        if (hidden) check(b > 0u, "boxes", songs[i]);
        else if (b == 0u) shown++;
        else printf("skip no font here for %s\n", songs[i]);
        for (uint32_t k = 0; k < n && !hidden; k++) {
            if (out[k].font == 0u || out[k].gid == UI_BOX_GLYPH) continue;
            UiLetterPicture p;
            if (ui_letters_draw(out[k].font, 56, out[k].gid, 0, &p)) check(p.w > 0u && p.h > 0u && p.h < 40u, "picture", songs[i]);
            free(p.px);
        }
    }
    // The cursor stands at the edge of every letter, from one end of the line to the other.
    const char *typed[] = { "夜に駆ける", "ก้อนหิน", "तुम ही हो", "حبيبي نور", "🇯🇵 x" };
    for (size_t i = 0; i < sizeof typed / sizeof *typed; i++) {
        const uint8_t *s = (const uint8_t *)typed[i];
        uint32_t len = (uint32_t)strlen(typed[i]), n = cut_letters(s, len);
        uint64_t stops[64] = { 0 };
        float at[64];
        bool back = i == 3u;
        for (uint32_t k = 0; k < n; k++) stops[k + 1u] = g_letters[k].end;
        shape(typed[i], &w);
        check(ui_letters_cursor(inter, 56, s, len, stops, n + 1u, at), "cursor", typed[i]);
        check(fabsf(at[0] - (back ? w : 0.0f)) < 0.01f && fabsf(at[n] - (back ? 0.0f : w)) < 0.01f, "cursor at the ends", typed[i]);
        for (uint32_t k = 0; k < n; k++) check(back ? at[k] > at[k + 1u] : at[k] < at[k + 1u], "cursor moves on", typed[i]);
    }
    if (hidden) {
        // Two boxes and two Latin letters: at the seam it stands beside the letter of the line's own direction.
        uint64_t stops[5] = { 0, 1, 2, 4, 6 };
        float at[5];
        shape("ab", &w);
        ui_letters_cursor(inter, 56, (const uint8_t *)"abאב", 6, stops, 5, at);
        check(fabsf(at[2] - w) < 0.01f && fabsf(at[3] - w - 10.0f) < 0.01f && fabsf(at[4] - w - 20.0f) < 0.01f, "cursor where directions meet", "abאב");
        check(shape("夜に駆", &w) == 3u && boxes(3) == 3u, "one box a letter", "夜に駆");
        // Read right to left, a number and Latin inside left to right, brackets with what they hold.
        order("ab אב 12", "0 1 2 8 9 7 5 3");
        order("אב ab 12", "5 6 7 8 9 4 2 0");
        order("אב (ab)", "8 6 7 5 4 2 0");
        order("ab (אב)", "0 1 2 3 6 4 8");
        order("اب 12", "5 6 4 2 0");
    } else {
        for (uint32_t i = 0; i < g_found_n; i++) {
            const char *want = kind_family(g_found[i].kind);
            FcPattern *all = want ? ask_fontconfig(want, g_found[i].kind, g_found[i].weight, false, &(uint32_t){ ' ' }, 0) : NULL;
            FcChar8 *path = NULL;
            int index = 0;
            if (all && FcPatternGetString(all, FC_FILE, 0, &path) == FcResultMatch && FcPatternGetInteger(all, FC_INDEX, 0, &index) == FcResultMatch)
                check(strcmp((char *)path, g_found[i].path) == 0 && index == g_found[i].index, "the country's own face", want);
            if (all) FcPatternDestroy(all);
        }
    }
    if (!hidden) {
        // One mapping of each file, however many of its faces are open.
        for (uint32_t i = 0; i < OPEN_CAP; i++) {
            const char *path = g_open[i].font ? g_found[g_open[i].font - 1u].path : NULL;
            if (path) check(mappings(path) == 1u, "one mapping a file", path);
        }
        // A rest closes FreeType's faces and drops the files' pages; a letter drawn after it is the same.
        uint32_t n = shape("夜に駆ける", &w);
        UiLetterPicture before, after;
        if (n > 0u && out[0].font != 0u && out[0].gid != UI_BOX_GLYPH && ui_letters_draw(out[0].font, 56, out[0].gid, 1, &before)) {
            ui_letters_rest();
            bool none = true;
            for (uint32_t i = 0; i < OPEN_CAP; i++) none = none && !g_open[i].ft;
            check(none, "no FreeType face after a rest", "");
            check(shape("夜に駆ける", &w) == n && ui_letters_draw(out[0].font, 56, out[0].gid, 1, &after) && same_picture(&before, &after), "the same letter after a rest", "夜");
            free(before.px); free(after.px);
        }
    }
    printf("%s: %u of %u shown, %u faces\n", failed ? "FAILED" : "ok", shown, songs_n, g_found_n);
    return failed ? 1 : 0;
}
