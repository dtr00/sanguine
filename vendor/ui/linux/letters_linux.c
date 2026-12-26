// Every script the computer has a font for (see letters_linux.h). A line is cut into letters with
// their accents, each letter gets a face that has it, and runs of one face, script and direction are
// shaped by HarfBuzz and put in the order they are read. No face is opened until a line has a letter
// the window's own face lacks.
#define _POSIX_C_SOURCE 200809L
#define _DEFAULT_SOURCE // madvise, MAP_NORESERVE
#include "letters_linux.h"
#if UI_LINUX_HAS_TEXT
#include "../ui_ime.h"
#include <fcntl.h>
#include <math.h>
#include <pthread.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <unistd.h>
#include <fontconfig/fontconfig.h>
#include <ft2build.h>
#include FT_FREETYPE_H
#include FT_MULTIPLE_MASTERS_H
#include <hb-ot.h>

// Faces kept open at once. Their files are mapped, not read in.
#define OPEN_CAP  8u
// Of those, the ones FreeType has open too, to draw letters not drawn before: a large face costs it 1 MB.
#define DRAW_CAP  2u
// Faces ever found; each is a path and a reference to Fontconfig's own list of its letters.
#define FOUND_CAP 128u
#define NOBODY_CAP 64u

// What a face was asked for: a script's own tag, or one of these.
#define KIND_JA    HB_TAG('j', 'a', ' ', ' ')
#define KIND_KO    HB_TAG('k', 'o', ' ', ' ')
#define KIND_ZH_CN HB_TAG('z', 'h', 'c', 'n')
#define KIND_ZH_TW HB_TAG('z', 'h', 't', 'w')
#define KIND_EMOJI HB_TAG('e', 'm', 'o', 'j')

typedef struct {
    char      *path;
    char      *variations;
    int        index; // the face in the file, and in the upper half which of its ready-made weights
    uint32_t   kind;
    int        weight;
    FcCharSet *has;
} Found;

// Open faces from one file share its mapping, and those of one face in it their HarfBuzz face and FreeType face:
// a font file of all CJK, as Noto's, serves each of the four kinds from one mapping of 18 MB. A shared FreeType
// face is at the size and weight of whoever set them last (its generic.data), and set again for anyone else.
typedef struct {
    uint32_t   font; // its place in g_found, counted from 1; 0 is an empty slot
    uint32_t   px_q4;
    uint64_t   last_use, last_draw;
    hb_blob_t *blob;
    hb_font_t *hb;
    FT_Face    ft;
} Open;

// One letter with its accents and joiners: never split between faces.
typedef struct {
    uint32_t    at, end;
    uint32_t    cp;
    hb_script_t script;
    uint32_t    font;
    uint8_t     level;
    bool        reset; // a space or an unseen mark, which takes the line's direction at its end
} Letter;

typedef struct { uint32_t first, count; uint8_t level; } Run;

static pthread_mutex_t g_mu = PTHREAD_MUTEX_INITIALIZER;
static Found           g_found[FOUND_CAP];
static uint32_t        g_found_n;
static Open            g_open[OPEN_CAP];
static uint64_t        g_clock;
static uint32_t        g_nobody[NOBODY_CAP]; // letters no face has
static uint32_t        g_nobody_n;
static FT_Library      g_ft;
static hb_buffer_t    *g_buf;
static Letter          g_letters[UI_LETTERS_MAX];
static Run             g_runs[UI_LETTERS_MAX];

// Font given to a letter nobody has.
#define NOBODY UINT32_MAX

// ---- Fontconfig, unloaded while nobody sees the window ----

static pthread_mutex_t g_fc_mu = PTHREAD_MUTEX_INITIALIZER;
static bool            g_fc_loaded;

bool ui_fonts_begin(void) {
    pthread_mutex_lock(&g_fc_mu);
    if (!g_fc_loaded) g_fc_loaded = FcInit() != FcFalse;
    if (!g_fc_loaded) pthread_mutex_unlock(&g_fc_mu);
    return g_fc_loaded;
}

void ui_fonts_end(void) { pthread_mutex_unlock(&g_fc_mu); }

void ui_fonts_rest(void) {
    pthread_mutex_lock(&g_fc_mu);
    if (g_fc_loaded) FcFini();
    g_fc_loaded = false;
    pthread_mutex_unlock(&g_fc_mu);
}

// ---- what a letter is ----

static uint32_t next_scalar(const uint8_t *s, uint32_t len, uint32_t *at) {
    uint32_t cp = ui_utf8_scalar_at(s, len, *at);
    uint8_t b = s[*at];
    *at += (cp == 0xFFFDu && !(b == 0xEFu && *at + 2u < len && s[*at + 1u] == 0xBFu && s[*at + 2u] == 0xBDu)) ? 1u
        : cp < 0x80u ? 1u : cp < 0x800u ? 2u : cp < 0x10000u ? 3u : 4u;
    return cp;
}

// Shown in color unless the text says otherwise (Unicode's Emoji_Presentation).
static bool is_emoji(uint32_t c) {
    if (c >= 0x1F000u) {
        return c == 0x1F004u || c == 0x1F0CFu || c == 0x1F18Eu || (c >= 0x1F191u && c <= 0x1F19Au) || (c >= 0x1F1E6u && c <= 0x1F202u) ||
               c == 0x1F21Au || c == 0x1F22Fu || (c >= 0x1F232u && c <= 0x1F23Au) || c == 0x1F250u || c == 0x1F251u ||
               (c >= 0x1F300u && c <= 0x1F6FFu) || (c >= 0x1F7E0u && c <= 0x1F7F0u) || (c >= 0x1F90Cu && c <= 0x1FAFFu);
    }
    if (c < 0x231Au || c > 0x2B55u) return false;
    static const uint16_t some[] = {
        0x231A, 0x231B, 0x23E9, 0x23EA, 0x23EB, 0x23EC, 0x23F0, 0x23F3, 0x25FD, 0x25FE, 0x2614, 0x2615, 0x2648, 0x2649, 0x264A,
        0x264B, 0x264C, 0x264D, 0x264E, 0x264F, 0x2650, 0x2651, 0x2652, 0x2653, 0x267F, 0x2693, 0x26A1, 0x26AA, 0x26AB, 0x26BD,
        0x26BE, 0x26C4, 0x26C5, 0x26CE, 0x26D4, 0x26EA, 0x26F2, 0x26F3, 0x26F5, 0x26FA, 0x26FD, 0x2705, 0x270A, 0x270B, 0x2728,
        0x274C, 0x274E, 0x2753, 0x2754, 0x2755, 0x2757, 0x2795, 0x2796, 0x2797, 0x27B0, 0x27BF, 0x2B1B, 0x2B1C, 0x2B50, 0x2B55,
    };
    for (size_t i = 0; i < sizeof some / sizeof *some; i++) if (some[i] == c) return true;
    return false;
}

// Changes how its neighbours look and has no look of its own.
static bool is_unseen(uint32_t c) {
    return c == 0x34Fu || c == 0x61Cu || (c >= 0x180Bu && c <= 0x180Fu) || (c >= 0x200Bu && c <= 0x200Fu) || (c >= 0x202Au && c <= 0x202Eu) ||
           (c >= 0x2060u && c <= 0x206Fu) || (c >= 0xFE00u && c <= 0xFE0Fu) || c == 0xFEFFu || (c >= 0xE0000u && c <= 0xE0FFFu);
}

static bool is_mark(uint32_t c) {
    hb_unicode_general_category_t g = hb_unicode_general_category(hb_unicode_funcs_get_default(), c);
    return g == HB_UNICODE_GENERAL_CATEGORY_NON_SPACING_MARK || g == HB_UNICODE_GENERAL_CATEGORY_SPACING_MARK || g == HB_UNICODE_GENERAL_CATEGORY_ENCLOSING_MARK;
}

bool ui_letters_needed(const uint8_t *s, uint32_t len) {
    for (uint32_t at = 0; at < len;) {
        if (s[at] < 0xD6u) { at++; continue; } // below U+0590
        uint32_t c = next_scalar(s, len, &at);
        if ((c >= 0x590u && c < 0x1C80u) || (c >= 0x1C90u && c < 0x1D00u) || (c >= 0x200Du && c <= 0x200Fu) || (c >= 0x202Au && c <= 0x202Eu) ||
            (c >= 0x2E80u && c != 0xFFFDu) || is_emoji(c)) return true;
    }
    return false;
}

// ---- reading order (Unicode's UAX #9 without embeddings, as the text cursor's bidi.blood has it) ----

enum { L, R, AL, EN, AN, ES, ET, CS, NSM, WS, ON, BN };

static uint8_t direction_class(uint32_t c) {
    if ((c >= '0' && c <= '9') || (c >= 0x6F0u && c <= 0x6F9u) || c == 0xB2u || c == 0xB3u || c == 0xB9u || c == 0x2070u ||
        (c >= 0x2074u && c <= 0x2079u) || (c >= 0x2080u && c <= 0x2089u)) return EN;
    if ((c >= 0x660u && c <= 0x669u) || c == 0x66Bu || c == 0x66Cu || (c >= 0x600u && c <= 0x605u) || c == 0x6DDu || c == 0x890u || c == 0x891u || c == 0x8E2u) return AN;
    if (c == '+' || c == '-' || c == 0x2212u) return ES;
    if (c == '#' || c == '$' || c == '%' || (c >= 0xA2u && c <= 0xA5u) || c == 0xB0u || c == 0xB1u || c == 0x609u || c == 0x60Au || c == 0x66Au ||
        c == 0x2030u || c == 0x2031u || (c >= 0x20A0u && c <= 0x20CFu)) return ET;
    if (c == ',' || c == '.' || c == ':' || c == '/' || c == 0xA0u || c == 0x60Cu || c == 0x202Fu || c == 0x2044u) return CS;
    if (c == '\t') return WS;
    if (c == 0x200Eu) return L;
    if (c == 0x200Fu) return R;
    if (c == 0x61Cu) return AL;
    hb_unicode_general_category_t g = hb_unicode_general_category(hb_unicode_funcs_get_default(), c);
    switch (g) {
    case HB_UNICODE_GENERAL_CATEGORY_NON_SPACING_MARK:
    case HB_UNICODE_GENERAL_CATEGORY_ENCLOSING_MARK: return NSM;
    case HB_UNICODE_GENERAL_CATEGORY_CONTROL:
    case HB_UNICODE_GENERAL_CATEGORY_FORMAT: return c >= 0x2066u && c <= 0x2069u ? ON : BN;
    case HB_UNICODE_GENERAL_CATEGORY_SPACE_SEPARATOR:
    case HB_UNICODE_GENERAL_CATEGORY_LINE_SEPARATOR:
    case HB_UNICODE_GENERAL_CATEGORY_PARAGRAPH_SEPARATOR: return WS;
    default: break;
    }
    if ((c >= 0x590u && c <= 0x5FFu) || (c >= 0x7C0u && c <= 0x85Fu) || (c >= 0xFB1Du && c <= 0xFB4Fu) || (c >= 0x10800u && c <= 0x10FFFu) ||
        (c >= 0x1E800u && c <= 0x1EDFFu) || (c >= 0x1EF00u && c <= 0x1EFFFu)) return R;
    if ((c >= 0x600u && c <= 0x7BFu) || (c >= 0x860u && c <= 0x8FFu) || (c >= 0xFB50u && c <= 0xFDFFu) || (c >= 0xFE70u && c <= 0xFEFEu) ||
        (c >= 0x1EE00u && c <= 0x1EEFFu)) return AL;
    switch (g) {
    case HB_UNICODE_GENERAL_CATEGORY_UPPERCASE_LETTER:
    case HB_UNICODE_GENERAL_CATEGORY_LOWERCASE_LETTER:
    case HB_UNICODE_GENERAL_CATEGORY_TITLECASE_LETTER:
    case HB_UNICODE_GENERAL_CATEGORY_MODIFIER_LETTER:
    case HB_UNICODE_GENERAL_CATEGORY_OTHER_LETTER:
    case HB_UNICODE_GENERAL_CATEGORY_SPACING_MARK:
    case HB_UNICODE_GENERAL_CATEGORY_DECIMAL_NUMBER:
    case HB_UNICODE_GENERAL_CATEGORY_LETTER_NUMBER:
    case HB_UNICODE_GENERAL_CATEGORY_OTHER_NUMBER:
    case HB_UNICODE_GENERAL_CATEGORY_UNASSIGNED:
    case HB_UNICODE_GENERAL_CATEGORY_PRIVATE_USE: return L;
    default: return ON;
    }
}

// Gives every letter its level: even is read left to right, odd right to left.
static void set_levels(uint32_t n) {
    bool turns = false;
    uint8_t base = L;
    bool known = false;
    for (uint32_t i = 0; i < n; i++) {
        uint8_t c = direction_class(g_letters[i].cp);
        g_letters[i].level = c;
        g_letters[i].reset = c == WS || c == BN || (g_letters[i].cp >= 0x2066u && g_letters[i].cp <= 0x2069u);
        if (c == R || c == AL || c == AN) turns = true;
        if (!known && (c == L || c == R || c == AL)) { known = true; base = c == L ? L : R; }
    }
    if (!turns) {
        for (uint32_t i = 0; i < n; i++) g_letters[i].level = 0;
        return;
    }
#define CLASS(i) g_letters[i].level
    // W1 to W3: accents follow their letter, digits after Arabic are Arabic numbers.
    uint8_t before = base, strong = base;
    for (uint32_t i = 0; i < n; i++) {
        if (CLASS(i) == BN) continue;
        if (CLASS(i) == NSM) CLASS(i) = before;
        before = CLASS(i);
        if (before == L || before == R || before == AL) strong = before;
        else if (before == EN && strong == AL) CLASS(i) = AN;
        if (before == AL) CLASS(i) = R;
    }
    // W4: one separator between two numbers of a kind belongs to them.
    before = ON;
    for (uint32_t i = 0; i < n; i++) {
        if (CLASS(i) == BN) continue;
        if (CLASS(i) == ES || CLASS(i) == CS) {
            uint32_t j = i + 1u;
            while (j < n && CLASS(j) == BN) j++;
            uint8_t after = j < n ? CLASS(j) : ON;
            if (before == after && (before == EN || (before == AN && CLASS(i) == CS))) CLASS(i) = before;
        }
        before = CLASS(i);
    }
    // W5: signs beside a number belong to it.
    bool beside = false;
    for (uint32_t i = 0; i < n; i++) {
        if (CLASS(i) == BN) continue;
        if (CLASS(i) == ET && beside) CLASS(i) = EN;
        beside = CLASS(i) == EN;
    }
    beside = false;
    for (uint32_t i = n; i-- > 0;) {
        if (CLASS(i) == BN) continue;
        if (CLASS(i) == ET && beside) CLASS(i) = EN;
        beside = CLASS(i) == EN;
    }
    // W6 and W7: what is left is neutral, and numbers in left-to-right text are like its letters.
    strong = base;
    for (uint32_t i = 0; i < n; i++) {
        if (CLASS(i) == ES || CLASS(i) == ET || CLASS(i) == CS || CLASS(i) == WS) CLASS(i) = ON;
        else if (CLASS(i) == L || CLASS(i) == R) strong = CLASS(i);
        else if (CLASS(i) == EN && strong == L) CLASS(i) = L;
    }
    // N1 and N2: neutrals take the direction they stand between, or the line's.
    before = base;
    for (uint32_t i = 0; i < n;) {
        if (CLASS(i) != ON && CLASS(i) != BN) { before = CLASS(i) == L ? L : R; i++; continue; }
        uint32_t j = i;
        while (j < n && (CLASS(j) == ON || CLASS(j) == BN)) j++;
        uint8_t after = j < n ? (CLASS(j) == L ? L : R) : base;
        for (; i < j; i++) CLASS(i) = before == after ? before : base;
    }
    // I1, I2 and L1: levels, with spaces at the end of the line back at the line's own.
    uint8_t line = base == R ? 1u : 0u;
    for (uint32_t i = 0; i < n; i++) CLASS(i) = CLASS(i) == R ? 1u : CLASS(i) == L ? (line ? 2u : 0u) : 2u;
    for (uint32_t i = n; i-- > 0 && g_letters[i].reset;) CLASS(i) = line;
#undef CLASS
}

// ---- which face ----

static uint32_t system_language(void) {
    const char *l = getenv("LC_ALL");
    if (!l || !*l) l = getenv("LC_CTYPE");
    if (!l || !*l) l = getenv("LANG");
    if (!l) return 0u;
    if (strncmp(l, "ja", 2) == 0) return KIND_JA;
    if (strncmp(l, "ko", 2) == 0) return KIND_KO;
    if (strncmp(l, "zh_TW", 5) == 0 || strncmp(l, "zh_HK", 5) == 0 || strncmp(l, "zh_MO", 5) == 0) return KIND_ZH_TW;
    return strncmp(l, "zh", 2) == 0 ? KIND_ZH_CN : 0u;
}

// Japanese, Korean and both kinds of Chinese share codes but not shapes. Kana is Japanese, hangul is
// Korean, bopomofo is Taiwan's. A line of only Chinese characters is the language whose everyday
// characters it fits best; when several fit alike, the system's, then simplified Chinese.
static uint32_t line_language(uint32_t n) {
    bool hangul = false, bopomofo = false;
    for (uint32_t i = 0; i < n; i++) {
        if (g_letters[i].script == HB_SCRIPT_HIRAGANA || g_letters[i].script == HB_SCRIPT_KATAKANA) return KIND_JA;
        hangul |= g_letters[i].script == HB_SCRIPT_HANGUL;
        bopomofo |= g_letters[i].script == HB_SCRIPT_BOPOMOFO;
    }
    if (hangul) return KIND_KO;
    if (bopomofo) return KIND_ZH_TW;
    static const struct { uint32_t kind; const char *lang; } ways[] = { { KIND_ZH_CN, "zh-cn" }, { KIND_ZH_TW, "zh-tw" }, { KIND_JA, "ja" } };
    uint32_t mine = system_language(), best = KIND_ZH_CN, fewest = UINT32_MAX;
    for (size_t w = 0; w < sizeof ways / sizeof *ways; w++) {
        const FcCharSet *set = FcLangGetCharSet((const FcChar8 *)ways[w].lang);
        uint32_t missing = 0;
        for (uint32_t i = 0; set && i < n; i++) missing += g_letters[i].script == HB_SCRIPT_HAN && !FcCharSetHasChar(set, g_letters[i].cp);
        // Korean uses the traditional characters.
        bool ours = ways[w].kind == mine || (mine == KIND_KO && ways[w].kind == KIND_ZH_TW);
        if (missing < fewest || (missing == fewest && ours)) { fewest = missing; best = ours ? mine : ways[w].kind; }
    }
    return best;
}

static bool is_cjk(hb_script_t s) {
    return s == HB_SCRIPT_HAN || s == HB_SCRIPT_HIRAGANA || s == HB_SCRIPT_KATAKANA || s == HB_SCRIPT_BOPOMOFO || s == HB_SCRIPT_HANGUL;
}

static const char *kind_language(uint32_t kind) {
    return kind == KIND_JA ? "ja" : kind == KIND_KO ? "ko" : kind == KIND_ZH_CN ? "zh-cn" : kind == KIND_ZH_TW ? "zh-tw" : NULL;
}

// A face made for one of these, when the computer has it, instead of a face that has a bit of
// everything in two weights (DejaVu) or another country's shapes.
static const char *kind_family(uint32_t kind) {
    switch (kind) {
    case KIND_JA:                return "Noto Sans CJK JP";
    case KIND_KO:                return "Noto Sans CJK KR";
    case KIND_ZH_CN:             return "Noto Sans CJK SC";
    case KIND_ZH_TW:             return "Noto Sans CJK TC";
    case HB_SCRIPT_ARABIC:       return "Noto Sans Arabic";
    case HB_SCRIPT_HEBREW:       return "Noto Sans Hebrew";
    case HB_SCRIPT_ARMENIAN:     return "Noto Sans Armenian";
    case HB_SCRIPT_GEORGIAN:     return "Noto Sans Georgian";
    case HB_SCRIPT_LAO:          return "Noto Sans Lao";
    default:                     return NULL;
    }
}

static bool has_all(const FcCharSet *has, const uint32_t *cps, uint32_t n) {
    for (uint32_t i = 0; i < n; i++) if (!FcCharSetHasChar(has, cps[i])) return false;
    return true;
}

// Fontconfig's best face with all of 'cps', or NULL. With 'family', only that family counts.
static FcPattern *ask_fontconfig(const char *family, uint32_t kind, int weight, bool color, const uint32_t *cps, uint32_t n) {
    FcPattern *want = FcPatternCreate();
    FcCharSet *set = FcCharSetCreate();
    FcPattern *got = NULL;
    if (want && set) {
        for (uint32_t i = 0; i < n; i++) FcCharSetAddChar(set, cps[i]);
        if (family) FcPatternAddString(want, FC_FAMILY, (const FcChar8 *)family);
        const char *lang = kind_language(kind);
        if (lang) FcPatternAddString(want, FC_LANG, (const FcChar8 *)lang);
        FcPatternAddCharSet(want, FC_CHARSET, set);
        FcPatternAddInteger(want, FC_WEIGHT, weight);
        FcPatternAddBool(want, FC_COLOR, color ? FcTrue : FcFalse);
        if (!color) FcPatternAddBool(want, FC_SCALABLE, FcTrue);
        FcConfigSubstitute(NULL, want, FcMatchPattern);
        FcDefaultSubstitute(want);
        FcResult res = FcResultNoMatch;
        got = FcFontMatch(NULL, want, &res);
    }
    if (set) FcCharSetDestroy(set);
    if (want) FcPatternDestroy(want);
    if (!got) return NULL;
    FcCharSet *has = NULL;
    bool ok = FcPatternGetCharSet(got, FC_CHARSET, 0, &has) == FcResultMatch && has_all(has, cps, n);
    if (ok && family) {
        FcChar8 *name = NULL;
        ok = false;
        for (int i = 0; !ok && FcPatternGetString(got, FC_FAMILY, i, &name) == FcResultMatch; i++) ok = strcmp((const char *)name, family) == 0;
    }
    if (!ok) { FcPatternDestroy(got); return NULL; }
    return got;
}

static FcPattern *find_face(uint32_t kind, int weight, const uint32_t *cps, uint32_t n) {
    FcPattern *got = ask_fontconfig(NULL, kind, weight, kind == KIND_EMOJI, cps, n);
    if (!got) return ask_fontconfig(NULL, kind, weight, kind != KIND_EMOJI, cps, n);
    const char *better = kind_family(kind);
    FcChar8 *name = NULL;
    if (better && FcPatternGetString(got, FC_FAMILY, 0, &name) == FcResultMatch &&
        (strncmp((const char *)name, "DejaVu", 6) == 0 || strncmp((const char *)name, "Noto Sans CJK", 13) == 0)) {
        FcPattern *made = ask_fontconfig(better, kind, weight, false, cps, n);
        if (made) { FcPatternDestroy(got); got = made; }
    }
    return got;
}

// The face for one letter, from the ones already found or from Fontconfig.
static uint32_t face_for(uint32_t kind, int weight, const uint32_t *cps, uint32_t n) {
    if (kind == KIND_EMOJI) weight = FC_WEIGHT_REGULAR;
    for (uint32_t i = 0; i < g_found_n; i++) {
        if (g_found[i].kind == kind && g_found[i].weight == weight && has_all(g_found[i].has, cps, n)) return i + 1u;
    }
    for (uint32_t i = 0; i < NOBODY_CAP && n == 1u; i++) if (g_nobody[i] == cps[0]) return NOBODY;
    bool found = false;
    if (g_found_n < FOUND_CAP && ui_fonts_begin()) {
        FcPattern *got = find_face(kind, weight, cps, n);
        FcChar8 *path = NULL, *variations = NULL;
        FcCharSet *has = NULL, *none = FcCharSetCreate();
        int index = 0;
        if (got && none && FcPatternGetString(got, FC_FILE, 0, &path) == FcResultMatch && FcPatternGetCharSet(got, FC_CHARSET, 0, &has) == FcResultMatch) {
            FcPatternGetInteger(got, FC_INDEX, 0, &index);
            FcPatternGetString(got, FC_FONT_VARIATIONS, 0, &variations);
            // A set of its own: Fontconfig's is part of its list of fonts, which could not be unloaded while this kept it.
            Found f = { .path = strdup((const char *)path), .variations = variations ? strdup((const char *)variations) : NULL,
                        .index = index, .kind = kind, .weight = weight, .has = FcCharSetUnion(has, none) };
            found = f.path && f.has;
            if (found) g_found[g_found_n++] = f;
            else { free(f.path); free(f.variations); if (f.has) FcCharSetDestroy(f.has); }
        }
        if (none) FcCharSetDestroy(none);
        if (got) FcPatternDestroy(got);
        ui_fonts_end();
    }
    if (found) return g_found_n;
    // The accents may be what is missing: better the bare letter than a box.
    if (n > 1u) return face_for(kind, weight, cps, 1u);
    g_nobody[g_nobody_n++ % NOBODY_CAP] = cps[0];
    return NOBODY;
}

// A font file mapped as it is, never written: its pages can be dropped at any time and come back from the file.
typedef struct { void *at; size_t size; } Mapped;

static void unmap_file(void *m) {
    munmap(((Mapped *)m)->at, ((Mapped *)m)->size);
    free(m);
}

static hb_blob_t *map_file(const char *path) {
    int fd = open(path, O_RDONLY | O_CLOEXEC);
    if (fd < 0) return NULL;
    struct stat st;
    void *at = MAP_FAILED;
    if (fstat(fd, &st) == 0 && st.st_size > 0) at = mmap(NULL, (size_t)st.st_size, PROT_READ, MAP_PRIVATE | MAP_NORESERVE, fd, 0);
    close(fd);
    if (at == MAP_FAILED) return NULL;
    Mapped *m = malloc(sizeof *m);
    if (!m) { munmap(at, (size_t)st.st_size); return NULL; }
    *m = (Mapped){ at, (size_t)st.st_size };
    return hb_blob_create_or_fail(at, (unsigned)m->size, HB_MEMORY_MODE_READONLY, m, unmap_file);
}

// Another open face of the file 'f' is in; with 'same' the same face in it, and with 'drawn' one FreeType has open.
static Open *open_kin(const Open *o, const Found *f, bool same, bool drawn) {
    for (uint32_t i = 0; i < OPEN_CAP; i++) {
        Open *k = &g_open[i];
        if (k == o || k->font == 0u || !k->blob || (drawn && !k->ft)) continue;
        const Found *kf = &g_found[k->font - 1u];
        if (strcmp(kf->path, f->path) == 0 && (!same || ((kf->index ^ f->index) & 0xFFFF) == 0)) return k;
    }
    return NULL;
}

static void drop_drawing(Open *o) {
    if (o->ft->generic.data == o) o->ft->generic.data = NULL;
    FT_Done_Face(o->ft);
    o->ft = NULL;
}

static void close_face(Open *o) {
    if (o->ft) drop_drawing(o);
    if (o->hb) hb_font_destroy(o->hb);
    if (o->blob) hb_blob_destroy(o->blob);
    memset(o, 0, sizeof *o);
}

// The borrowed face 'font' at a size, opened when it isn't; the one unused longest makes room.
static Open *open_face(uint32_t font, uint32_t px_q4) {
    if (font == 0u || font > g_found_n) return NULL;
    Open *o = &g_open[0];
    for (uint32_t i = 0; i < OPEN_CAP; i++) {
        if (g_open[i].font == font) { o = &g_open[i]; break; }
        if (g_open[i].last_use < o->last_use) o = &g_open[i];
    }
    if (o->font != font) {
        close_face(o);
        const Found *f = &g_found[font - 1u];
        const Open *kin = open_kin(o, f, false, false), *twin = open_kin(o, f, true, false);
        o->blob = kin ? hb_blob_reference(kin->blob) : map_file(f->path);
        if (!o->blob) return NULL;
        hb_face_t *face = twin ? hb_face_reference(hb_font_get_face(twin->hb)) : hb_face_create(o->blob, (unsigned)f->index & 0xFFFFu);
        o->hb = hb_font_create(face);
        hb_face_destroy(face);
        // 0x8000 there stands for a face whose weight is set by 'variations'.
        unsigned ready = (unsigned)f->index >> 16;
        if (ready != 0u && ready < 0x8000u) hb_font_set_var_named_instance(o->hb, ready - 1u);
        if (f->variations) {
            hb_variation_t v[8];
            unsigned n = 0;
            for (const char *p = f->variations; p && *p && n < 8u;) {
                const char *comma = strchr(p, ',');
                if (hb_variation_from_string(p, comma ? (int)(comma - p) : -1, &v[n])) n++;
                p = comma ? comma + 1 : NULL;
            }
            hb_font_set_variations(o->hb, v, n);
        }
        o->font = font;
    }
    if (o->px_q4 != px_q4) {
        hb_font_set_scale(o->hb, (int)px_q4 * 16, (int)px_q4 * 16);
        if (o->ft && o->ft->generic.data == o && FT_IS_SCALABLE(o->ft)) FT_Set_Char_Size(o->ft, 0, (FT_F26Dot6)(px_q4 * 16u), 72, 72);
        o->px_q4 = px_q4;
    }
    o->last_use = ++g_clock;
    return o;
}

// ---- a line ----

// Cuts the line into letters. A letter keeps its accents, a joined emoji all its parts, a flag both.
static uint32_t cut_letters(const uint8_t *s, uint32_t len) {
    hb_unicode_funcs_t *u = hb_unicode_funcs_get_default();
    uint32_t n = 0, last = 0;
    bool pair = false;
    for (uint32_t at = 0; at < len;) {
        uint32_t start = at, cp = next_scalar(s, len, &at);
        bool flag = cp >= 0x1F1E6u && cp <= 0x1F1FFu;
        if (n > 0u) {
            uint32_t base = g_letters[n - 1u].cp;
            bool joins = is_mark(cp) || cp == 0x200Cu || cp == 0x200Du || (cp >= 0x1F3FBu && cp <= 0x1F3FFu) || (cp >= 0xE0020u && cp <= 0xE007Fu) ||
                         (last == 0x200Du && base >= 0x2190u && cp >= 0x2190u) || (flag && pair);
            if (joins) {
                g_letters[n - 1u].end = at;
                last = cp;
                pair = false;
                continue;
            }
        }
        g_letters[n++] = (Letter){ .at = start, .end = at, .cp = cp, .script = hb_unicode_script(u, cp) };
        last = cp;
        pair = flag;
    }
    // Spaces, digits and punctuation belong to the script before them, or at the start after them.
    hb_script_t script = HB_SCRIPT_INVALID;
    for (uint32_t i = 0; i < n; i++) {
        hb_script_t one = g_letters[i].script;
        bool shared = one == HB_SCRIPT_COMMON || one == HB_SCRIPT_INHERITED || one == HB_SCRIPT_UNKNOWN;
        if (shared) { g_letters[i].script = script; continue; }
        if (script == HB_SCRIPT_INVALID) for (uint32_t j = 0; j < i; j++) g_letters[j].script = one;
        script = one;
    }
    if (script == HB_SCRIPT_INVALID) for (uint32_t i = 0; i < n; i++) g_letters[i].script = HB_SCRIPT_COMMON;
    return n;
}

// Whether the window's own face has a letter with its accents, together or one by one.
static bool own_has(hb_font_t *own, const uint32_t *cps, uint32_t n) {
    hb_codepoint_t gid = 0, whole = cps[0];
    bool each = true;
    for (uint32_t i = 0; i < n; i++) each = each && hb_font_get_nominal_glyph(own, cps[i], &gid);
    if (each) return true;
    for (uint32_t i = 1; i < n; i++) if (!hb_unicode_compose(hb_unicode_funcs_get_default(), whole, cps[i], &whole)) return false;
    return hb_font_get_nominal_glyph(own, whole, &gid);
}

static void choose_faces(hb_font_t *own, const uint8_t *s, uint32_t n) {
    int weight = 0;
    uint32_t language = 0u;
    for (uint32_t i = 0; i < n; i++) {
        Letter *l = &g_letters[i];
        uint32_t cps[16], m = 0;
        bool colored = is_emoji(l->cp), plain = false;
        for (uint32_t at = l->at; at < l->end && m < 16u;) {
            uint32_t cp = next_scalar(s, l->end, &at);
            if (cp == 0xFE0Fu) colored = true;
            else if (cp == 0xFE0Eu) plain = true;
            if (!is_unseen(cp)) cps[m++] = cp;
        }
        if (plain) colored = false;
        l->font = 0u;
        if (m == 0u || l->cp < 0x20u || (l->cp >= 0x7Fu && l->cp < 0xA0u)) continue;
        if (!colored && own_has(own, cps, m)) continue;
        if (weight == 0) weight = (int)lroundf((float)FcWeightFromOpenTypeDouble((double)hb_style_get_value(own, HB_STYLE_TAG_WEIGHT)));
        uint32_t kind = l->script;
        if (colored) kind = KIND_EMOJI;
        else if (l->script == HB_SCRIPT_HANGUL) kind = KIND_KO;
        else if (is_cjk(l->script)) {
            if (language == 0u) language = line_language(n);
            kind = language;
        }
        l->font = face_for(kind, weight, cps, m);
    }
}

static void push(UiShaped *out, uint32_t cap, uint32_t *n, double *width, UiShaped g) {
    if (*n < cap) out[*n] = g;
    (*n)++;
    *width += (double)g.adv;
}

// ui_letters_shape for at most UI_LETTERS_MAX bytes, with g_mu held. Leaves the line's letters in g_letters.
static uint32_t shape_line(hb_font_t *own, uint32_t px_q4, const uint8_t *s, uint32_t len, UiShaped *out, uint32_t cap, float *width_px, uint32_t *letters) {
    if (!g_buf) g_buf = hb_buffer_create();
    uint32_t n = cut_letters(s, len);
    choose_faces(own, s, n);
    set_levels(n);
    *letters = n;

    uint32_t runs = 0;
    uint8_t top = 0;
    for (uint32_t i = 0; i < n; i++) {
        Letter *l = &g_letters[i];
        // Han and kana are one run: a face draws them alike, and their spacing is one.
        if (is_cjk(l->script) && l->script != HB_SCRIPT_HANGUL) l->script = HB_SCRIPT_HAN;
        const Letter *p = i > 0u ? l - 1 : NULL;
        if (p && p->font == l->font && p->script == l->script && p->level == l->level) g_runs[runs - 1u].count++;
        else g_runs[runs++] = (Run){ i, 1u, l->level };
        if (l->level > top) top = l->level;
    }
    // L2: turn around every stretch at or above each level, highest first.
    for (uint8_t level = top; level > 0u; level--) {
        for (uint32_t i = 0; i < runs; i++) {
            uint32_t j = i;
            while (j < runs && g_runs[j].level >= level) j++;
            for (uint32_t a = i, b = j; a + 1u < b; a++) { b--; Run r = g_runs[a]; g_runs[a] = g_runs[b]; g_runs[b] = r; }
            if (j > i) i = j;
        }
    }

    uint32_t count = 0;
    double width = 0.0;
    float em = (float)px_q4 * 0.25f;
    for (uint32_t r = 0; r < runs; r++) {
        const Letter *first = &g_letters[g_runs[r].first], *end = first + g_runs[r].count;
        bool back = (first->level & 1u) != 0u;
        Open *o = first->font != 0u && first->font != NOBODY ? open_face(first->font, px_q4) : NULL;
        if (first->font != 0u && !o) {
            for (uint32_t i = 0; i < g_runs[r].count; i++) {
                const Letter *l = back ? end - 1 - i : first + i;
                push(out, cap, &count, &width, (UiShaped){ .gid = UI_BOX_GLYPH, .cluster = l->at, .adv = roundf(em * 0.7f) });
            }
            continue;
        }
        hb_buffer_clear_contents(g_buf);
        hb_buffer_add_utf8(g_buf, (const char *)s, (int)len, first->at, (int)(end[-1].end - first->at));
        hb_buffer_set_direction(g_buf, back ? HB_DIRECTION_RTL : HB_DIRECTION_LTR);
        hb_buffer_set_script(g_buf, first->script);
        const char *lang = o ? kind_language(g_found[first->font - 1u].kind) : NULL;
        hb_buffer_set_language(g_buf, lang ? hb_language_from_string(lang, -1) : hb_language_get_default());
        hb_shape(o ? o->hb : own, g_buf, NULL, 0);
        unsigned got = 0;
        const hb_glyph_info_t *info = hb_buffer_get_glyph_infos(g_buf, &got);
        const hb_glyph_position_t *pos = hb_buffer_get_glyph_positions(g_buf, &got);
        for (unsigned i = 0; i < got; i++) {
            UiShaped g = { info[i].codepoint, info[i].cluster, (float)pos[i].x_advance / 64.0f, (float)pos[i].x_offset / 64.0f, (float)pos[i].y_offset / 64.0f, first->font };
            uint32_t cp = g.gid == 0u ? ui_utf8_scalar_at(s, len, g.cluster) : ' ';
            if (cp > 0x20u && !(cp >= 0x7Fu && cp < 0xA0u)) g = (UiShaped){ .gid = UI_BOX_GLYPH, .cluster = g.cluster, .adv = roundf(em * 0.7f) };
            push(out, cap, &count, &width, g);
        }
    }
    *width_px = (float)width;
    return count;
}

uint32_t ui_letters_shape(hb_font_t *own, uint32_t px_q4, const uint8_t *s, uint32_t len, UiShaped *out, uint32_t cap, float *width_px) {
    *width_px = 0.0f;
    if (!own || !s || len == 0u) return 0u;
    if (len > UI_LETTERS_MAX) {
        len = UI_LETTERS_MAX;
        while (len > 0u && (s[len] & 0xC0u) == 0x80u) len--;
    }
    uint32_t letters = 0;
    pthread_mutex_lock(&g_mu);
    uint32_t count = shape_line(own, px_q4, s, len, out, cap, width_px, &letters);
    pthread_mutex_unlock(&g_mu);
    return count;
}

bool ui_letters_cursor(hb_font_t *own, uint32_t px_q4, const uint8_t *s, uint32_t len, const uint64_t *stops, uint64_t n, float *out) {
    static UiShaped glyphs[UI_LETTERS_MAX];
    // Each letter's edges, from the left of the line.
    static float left[UI_LETTERS_MAX], right[UI_LETTERS_MAX];
    if (!own || !s || len == 0u || len > UI_LETTERS_MAX) return false;
    float width = 0.0f;
    uint32_t letters = 0;
    pthread_mutex_lock(&g_mu);
    uint32_t count = shape_line(own, px_q4, s, len, glyphs, UI_LETTERS_MAX, &width, &letters);
    bool ok = count <= UI_LETTERS_MAX && letters > 0u;
    for (uint32_t i = 0; i < letters; i++) left[i] = -1.0f;
    float pen = 0.0f;
    for (uint32_t i = 0; ok && i < count; i++) {
        uint32_t lo = 0, hi = letters;
        while (hi - lo > 1u) { uint32_t mid = (lo + hi) / 2u; if (g_letters[mid].at <= glyphs[i].cluster) lo = mid; else hi = mid; }
        if (left[lo] < 0.0f) left[lo] = pen;
        pen += glyphs[i].adv;
        right[lo] = pen;
    }
    // Letters drawn as one glyph share its width evenly.
    for (uint32_t i = 0; ok && i < letters;) {
        uint32_t j = i + 1u;
        while (j < letters && left[j] < 0.0f) j++;
        float from = fmaxf(left[i], 0.0f), each = left[i] < 0.0f ? 0.0f : (right[i] - from) / (float)(j - i);
        for (uint32_t k = i; k < j; k++) {
            uint32_t place = (g_letters[i].level & 1u) != 0u ? j - 1u - k : k - i;
            left[k] = from + each * (float)place;
            right[k] = left[k] + each;
        }
        i = j;
    }
    // The line's own direction: that of its first letter with one.
    uint8_t base = L;
    for (uint32_t i = 0; i < letters; i++) {
        uint8_t c = direction_class(g_letters[i].cp);
        if (c == L || c == R || c == AL) { base = c; break; }
    }
    for (uint64_t k = 0, i = 0; ok && k < n; k++) {
        while (i < letters && g_letters[i].at < stops[k]) i++;
        if (i == 0u || i == letters) { out[k] = (i == 0u) == (base == L) ? 0.0f : pen; continue; }
        // Where directions meet, the cursor stands beside the letter of the outer one.
        const Letter *after = &g_letters[i], *before = after - 1;
        if (after->level <= before->level) out[k] = (after->level & 1u) != 0u ? right[i] : left[i];
        else out[k] = (before->level & 1u) != 0u ? left[i - 1u] : right[i - 1u];
    }
    pthread_mutex_unlock(&g_mu);
    return ok;
}

// ---- pictures ----

// A color bitmap made for one large size, averaged down to the size asked.
static bool shrink(const FT_Bitmap *bm, float by, UiLetterPicture *out) {
    uint32_t w = (uint32_t)fmaxf(1.0f, roundf((float)bm->width * by)), h = (uint32_t)fmaxf(1.0f, roundf((float)bm->rows * by));
    out->px = malloc((size_t)w * h * 4u);
    if (!out->px) return false;
    out->w = w; out->h = h;
    for (uint32_t y = 0; y < h; y++) {
        uint32_t y0 = y * bm->rows / h, y1 = (y + 1u) * bm->rows / h;
        if (y1 <= y0) y1 = y0 + 1u;
        for (uint32_t x = 0; x < w; x++) {
            uint32_t x0 = x * bm->width / w, x1 = (x + 1u) * bm->width / w, sum[4] = { 0 };
            if (x1 <= x0) x1 = x0 + 1u;
            for (uint32_t v = y0; v < y1; v++) {
                const uint8_t *row = bm->buffer + (ptrdiff_t)v * bm->pitch;
                for (uint32_t c = x0 * 4u; c < x1 * 4u; c++) sum[c & 3u] += row[c];
            }
            uint32_t of = (x1 - x0) * (y1 - y0);
            for (uint32_t c = 0; c < 4u; c++) out->px[(y * w + x) * 4u + c] = (uint8_t)((sum[c] + of / 2u) / of);
        }
    }
    return true;
}

// When the face 'ft' was last drawn from, by any open face that shares it.
static uint64_t last_drawn(FT_Face ft) {
    uint64_t last = 0;
    for (uint32_t i = 0; i < OPEN_CAP; i++) if (g_open[i].ft == ft && g_open[i].last_draw > last) last = g_open[i].last_draw;
    return last;
}

static bool open_for_drawing(Open *o) {
    o->last_draw = ++g_clock;
    if (o->ft && o->ft->generic.data == o) return true;
    const Found *f = &g_found[o->font - 1u];
    const Open *twin = o->ft ? NULL : open_kin(o, f, true, true);
    bool fresh = false;
    if (twin) {
        FT_Reference_Face(twin->ft);
        o->ft = twin->ft;
    } else if (!o->ft) {
        uint32_t drawing = 0;
        FT_Face oldest = NULL;
        for (uint32_t i = 0; i < OPEN_CAP; i++) {
            FT_Face ft = g_open[i].ft;
            bool before = false;
            for (uint32_t j = 0; j < i && !before; j++) before = g_open[j].ft == ft;
            if (!ft || before) continue;
            drawing++;
            if (!oldest || last_drawn(ft) < last_drawn(oldest)) oldest = ft;
        }
        if (drawing >= DRAW_CAP) for (uint32_t i = 0; i < OPEN_CAP; i++) if (g_open[i].ft == oldest) drop_drawing(&g_open[i]);
        if (!g_ft && FT_Init_FreeType(&g_ft) != 0) { g_ft = NULL; return false; }
        unsigned size = 0;
        const char *data = hb_blob_get_data(o->blob, &size);
        if (FT_New_Memory_Face(g_ft, (const FT_Byte *)data, (FT_Long)size, f->index & 0xFFFF, &o->ft) != 0) { o->ft = NULL; return false; }
        fresh = true;
    }
    unsigned n = 0;
    const int *at = hb_font_get_var_coords_normalized(o->hb, &n);
    if (n > 0u) {
        // The same weight that HarfBuzz was given.
        FT_Fixed coords[16];
        for (unsigned i = 0; i < n && i < 16u; i++) coords[i] = (FT_Fixed)at[i] * 4;
        FT_Set_Var_Blend_Coordinates(o->ft, n < 16u ? n : 16u, coords);
    } else if (!fresh && FT_HAS_MULTIPLE_MASTERS(o->ft)) FT_Set_Var_Blend_Coordinates(o->ft, 0, NULL);
    if (FT_IS_SCALABLE(o->ft)) FT_Set_Char_Size(o->ft, 0, (FT_F26Dot6)(o->px_q4 * 16u), 72, 72);
    else FT_Select_Size(o->ft, o->ft->num_fixed_sizes - 1);
    o->ft->generic.data = o;
    return true;
}

void ui_letters_rest(void) {
    pthread_mutex_lock(&g_mu);
    for (uint32_t i = 0; i < OPEN_CAP; i++) {
        Open *o = &g_open[i];
        if (o->ft) drop_drawing(o);
        unsigned size = 0;
        const char *at = o->blob ? hb_blob_get_data(o->blob, &size) : NULL;
        // map_file made it, so it starts on a page.
        if (at && size) madvise((void *)at, size, MADV_DONTNEED);
    }
    pthread_mutex_unlock(&g_mu);
}

bool ui_letters_draw(uint32_t font, uint32_t px_q4, uint32_t gid, uint32_t subbin, UiLetterPicture *out) {
    memset(out, 0, sizeof *out);
    pthread_mutex_lock(&g_mu);
    Open *o = open_face(font, px_q4);
    if (o && open_for_drawing(o)) {
        FT_Vector delta = { (FT_Pos)(subbin * 16u), 0 };
        bool fixed = !FT_IS_SCALABLE(o->ft);
        if (!fixed) FT_Set_Transform(o->ft, NULL, &delta);
        FT_Int32 flags = FT_LOAD_DEFAULT | FT_LOAD_TARGET_LIGHT | (FT_HAS_COLOR(o->ft) ? FT_LOAD_COLOR : 0);
        FT_GlyphSlot g = o->ft->glyph;
        if (FT_Load_Glyph(o->ft, gid, flags) == 0 && (g->format == FT_GLYPH_FORMAT_BITMAP || FT_Render_Glyph(g, FT_RENDER_MODE_NORMAL) == 0) &&
            g->bitmap.width > 0u && g->bitmap.rows > 0u && g->bitmap.pitch > 0) {
            const FT_Bitmap *bm = &g->bitmap;
            float by = fixed ? (float)px_q4 * 0.25f / (float)o->ft->size->metrics.y_ppem : 1.0f;
            out->left = (int32_t)lroundf((float)g->bitmap_left * by);
            out->top = (int32_t)lroundf((float)g->bitmap_top * by);
            if (bm->pixel_mode == FT_PIXEL_MODE_BGRA) {
                out->color = shrink(bm, by, out);
#if !UI_LINUX_SOFT
                // The graphics card's shader draws one color: the darker the emoji, the more ink.
                for (uint32_t i = 0; out->color && i < out->w * out->h; i++) {
                    const uint8_t *p = out->px + i * 4u;
                    out->px[i] = (uint8_t)(p[3] - (p[0] + p[1] * 2u + p[2]) / 6u);
                }
                out->color = false;
#endif
            } else if (bm->pixel_mode == FT_PIXEL_MODE_GRAY && (out->px = malloc((size_t)bm->width * bm->rows)) != NULL) {
                out->w = bm->width; out->h = bm->rows;
                for (uint32_t y = 0; y < bm->rows; y++) memcpy(out->px + (size_t)y * bm->width, bm->buffer + (ptrdiff_t)y * bm->pitch, bm->width);
            }
        }
    }
    pthread_mutex_unlock(&g_mu);
    return out->px != NULL;
}
#endif
