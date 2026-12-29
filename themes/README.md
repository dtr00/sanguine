# Themes

Sanguine can look the way you like. Settings > Themes has it all: colors for the whole window, "Start customizing" to point at any part and change it, and themes that others made.

| [Arcade](arcade) | [Dusk](dusk) | [Newsprint](newsprint) |
|---|---|---|
| ![Arcade](arcade/picture.jpg) | ![Dusk](dusk/picture.jpg) | ![Newsprint](newsprint/picture.jpg) |

**To add one:** open its page, download the `.sanguine-theme` file, and select "Add theme" in Settings > Themes.

**If a theme gets in the way:** Ctrl+Shift+F12 (⌘⇧F12 on a Mac) turns themes off and on, and `sanguine --no-theme` starts without one. No theme can hide or move the settings, the login or notices, and they take its colors only while those can be read.

## Make your own

1. Select "Start customizing", point at something and change it, or add pictures, words and emoji and drag them where you want them. Or select "Open file" and write CSS. Each save shows within a second.
2. Select "Export theme". It asks for your name, which others see and you can leave empty. What you get is one file with your pictures and fonts in it, for others to add.

```css
/* @name Night train
   @author Your name */

:root {
  --background: #101018;
  --foreground: #f4f1ea;
  --primary: #e11d48;
}

.song-row { border-radius: 12px; }
.song-row:hover { background: #1c1c2a; }
.song-row.playing .song-title { color: gold; }
.sidebar::after { content: "🚂"; font-size: 28px; }
```

It is ordinary CSS, read by Sanguine itself and not by a browser, so it knows less than a browser does. A line it can't use is skipped and named in the settings with its number, and the rest works.

A theme's folder has `theme.css` with its pictures (PNG, JPEG, GIF) and fonts (TTF, OTF) beside it. To pack it by hand, zip those files and call the result `something.sanguine-theme`. A theme can take 12 MB packed and 24 MB unpacked, have 40 files, 256 KB of CSS, pictures up to 8 MB, 4096 pixels a side and 8 million in all, GIFs of up to 240 frames, and 4 fonts of up to 4 MB. It can't load anything from the web.

## Selectors

- `.sidebar`, and `.sidebar .cover` for a cover in the sidebar, and `.cover, .card` for both
- `:hover`, and `:active` for the moment something is pressed or has the keyboard. Without them, a part keeps the color you gave it, a shade lighter or darker
- `.song-row.playing` for the song that plays
- `.window` for the whole window, which takes only a background and `color`
- `.sidebar .added-1` to `.sidebar .added-40` to add something, with `content: "words"`, or `content: ""` with a picture, a color or a size. `.sidebar::before` and `.sidebar::after` work too. These parts can hold additions: `.window` `.title-bar` `.sidebar` `.page` `.page-header` `.queue` `.player-bar`
- `@media (prefers-color-scheme: dark)` and `light`, for one look alone
- `@font-face { font-family: "Name"; src: url("file.ttf"); }`

If two rules are about the same part, the one that says more counts, and of two alike the later. Your own changes count over any theme.

## Variables

Set them on `:root`. Name the first three and Sanguine works out the rest.

| Variable | What it colors |
|---|---|
| `--background` | The page |
| `--foreground` | Words and icons |
| `--primary` | Buttons, sliders, what plays |
| `--primary-icon` `--primary-text` `--primary-hover` `--primary-foreground` | The same for icons and words on the page, under the pointer, and what is on it |
| `--sidebar` | The window around the page |
| `--card` | Cards, menus and dialogs |
| `--muted` | Quiet grounds, and the empty part of a slider |
| `--muted-foreground` | Quiet words |
| `--border` `--input` | Lines, and the edges of buttons and fields |
| `--field` | Fields and outlined buttons |
| `--hover` `--pressed` `--selected` | Rows under the pointer, held down, and selected |
| `--band` | Behind the headings of songs |
| `--sung` | Lyrics that were sung |
| `--disabled` | Icons that can't be used now |
| `--destructive` | What went wrong |
| `--scrim` | Over the window behind a dialog |
| `--scrollbar` | Scroll bars |

`--radius` is how round corners are, such as `0px`. `--font` is `monospace`, `system-ui`, or a font of the theme. Any other name is yours: `--mine: #123456` and then `var(--mine)`, or `var(--mine, red)` for when it isn't set.

## Properties

| Property | Values |
|---|---|
| `background` `background-color` | A color, a gradient, `url("picture.png")` or `none` |
| `background-image` | A gradient, `url("picture.gif")` or `none` |
| `background-size` | `cover`, `contain` or `100% 100%` |
| `color` | A color. The words in the part take it too, and so does the icon of a button |
| `border` `border-width` `border-color` | `1px solid red` |
| `border-radius` | One to four lengths |
| `box-shadow` | `0 4px 12px rgb(0 0 0 / 40%)` or `none` |
| `opacity` | `0.5` or `50%` |
| `padding` `padding-left` `padding-top` `padding-right` `padding-bottom` | Lengths |
| `gap` | The room between what is in the part |
| `width` `height` `min-width` `min-height` `max-width` `max-height` | Lengths |
| `display` | `none` hides the part, for the keyboard and screen readers too |
| `order` | `1` on `.sidebar` puts it on the right, `-1` on `.player-bar` puts it at the top |
| `font-size` | `6px` to `48px`, and to `200px` for what you add |
| `font-weight` | `400`, `500` or `600` |
| `font-family` | `Inter`, `system-ui`, `monospace`, or a font of the theme |
| `text-align` | `left`, `center` or `right` |
| `content` | Words between quotes, for what you add |
| `position` | `absolute` has an addition lie free over its part, and `static` puts it back in line |
| `left` `top` `right` `bottom` | How far it is from the part's edges then: `12px`, `50%`, `calc(50% - 80px)` or `auto`. It is cut off at them |
| `z-index` | `-1` puts it behind what is in the part |

Lengths are in `px`. Colors are `#e11d48`, `rgb()`, `hsl()`, `oklch()`, `color-mix(in srgb, …)`, `transparent` or a name such as `tomato`. Gradients go from one color to another, up, down, left or right: `linear-gradient(to right, red, gold)`. Under `:hover` and `:active` only the background color, `color`, `border-color` and `opacity` change.

## Parts

Point at anything with "Start customizing" to see its name.

| Where | Names |
|---|---|
| The window | `.window` `.title-bar` `.library-button` `.back-button` `.forward-button` `.brand` `.logo` `.brand-name` `.search` `.profile-button` `.window-button` |
| Sidebar | `.sidebar` `.home-row` `.home-name` `.library-heading` `.new-button` `.playlist-row` `.playlist-cover` `.playlist-name` `.sidebar-card` |
| Playlist and album pages | `.page` `.page-header` `.page-light` `.page-cover` `.page-title` `.page-maker` `.play-button` `.more-button` `.song-header` `.song-header-bar` `.empty-text` `.song-row` `.song-title` `.song-artist` `.song-album` `.song-cover` `.song-number` `.like-button` `.song-time` `.song-line` |
| Home | `.shortcut` `.shortcut-cover` `.shortcut-name` `.section-heading` `.tile` `.tile-cover` `.tile-name` `.tile-note` `.tile-play` |
| Artist pages and search | `.release-card` `.likes-card` `.chip` `.top-card` `.top-cover` |
| Lyrics | `.lyrics-line` `.lyrics-text` `.lyrics-source` |
| Queue | `.queue` `.queue-header` `.queue-title` `.close-button` `.queue-heading` `.queue-row` `.queue-cover` `.queue-song` `.queue-artist` |
| Player bar | `.player-bar` `.now-playing` `.now-cover` `.now-title` `.now-artist` `.controls` `.play-pause` `.shuffle-button` `.previous-button` `.next-button` `.repeat-button` `.progress` `.clock` `.lyrics-button` `.queue-button` `.devices-button` `.volume` `.volume-button` `.volume-bar` |
| Menus and dialogs | `.menu` `.menu-row` `.menu-text` `.dialog` `.dialog-title` `.dialog-button` `.dialog-text` |
| In many places | `.card` `.cover` `.icon-button` `.queue-now` `.sidebar-name` `.sidebar-row` |

## What can't be done

Scripts, HTML, blur, filters, turning or scaling, `@keyframes` and transitions, more than two colors in a gradient, and moving parts anywhere else than `order` says. Rows of long lists keep their height. A moving GIF is drawn again for each of its frames while the window can be seen, and holds still when your system asks for less motion.
