Copied from https://github.com/anomalyco/blood at v0.0.22 (MIT, see LICENSE-blood): its `pkg/abi` and
`pkg/ui`, without tests and without the Android, web, terminal, inbox, desktop and example packages.

They live here rather than being downloaded because Sanguine changes them. To take a newer copy from
Blood: replace `abi/` and `ui/`, change `include: ["pkg/` to `include: ["vendor/` in every
`package.blood`, drop the references to the removed tests, and carry over the changes listed below.

## Changed from Blood's copy

- `ui/linux/wgpu_linux.c` starts only the Vulkan backend, loads only the graphics driver of the chip
  the screen is plugged into (`ui/linux/gpu_pick.h`, checked by `scripts/tests/gpu-pick`). Together with handing big
  freed blocks of memory back to the system (now in `ui/linux/memory_linux.c`, below) these took the window from about 77 MB to
  about 61 MB on a computer with an NVIDIA card and an unused Radeon chip. If the chosen driver
  doesn't work, every driver is loaded as before. `BLOOD_UI_ALL_GPUS=1` turns the choosing off, and
  Vulkan's own `VK_DRIVER_FILES` is respected.
- The window is drawn on the processor by default, with no graphics driver loaded at all:
  `ui/soft_raster.inc` does the drawing (in 32-pixel tiles, redrawing only those that changed),
  `ui/linux/soft_linux.inc` hands the picture to Wayland or X11, and `ui/linux/draw_shared.inc` holds
  what both renderers share. Lines mix their edges in sRGB, as a browser does, so that they look equally
  thick in light and dark. The graphics-card renderer above is still there behind
  `-DUI_LINUX_SOFT=0` with `BLOOD_CC=scripts/wgpu-cc`.
- On Windows, too, the window is drawn on the processor by default (`ui/win/soft_win.c`), and GDI hands what changed to the desktop.
  Blood's copy draws with Direct3D 12, whose driver took more memory than all the rest of the window: 41 MB of its own at rest on
  a computer without a graphics card, where it is now 13. That renderer is still there behind `-DUI_WIN_SOFT=0`,
  which `smoke_win.c` and `smoke_shell_win.c` need as well. What both systems
  share of drawing this way is in `ui/soft_types.inc` and `ui/soft_scene.inc`, and `ui/win/pages_win.h` and `ui/win/threads_win.h`
  stand in for Linux's calls. A window that animates makes each frame as the desktop begins on its next picture, told by a
  timer of its own (`ui_gpu_frame_latency_handle`), and one that has drawn nothing new for ten seconds rests, as on Linux.
  `ui/win/text_win.c` takes its sheet of glyphs and its shaped words by the page, where clearing them wrote to all 4 MB.
- `ui.ring_bell` (`ui/window/bell.blood`) wakes a window on Windows from another thread: `Shell.fd` is given `ui.BELL` there, as the
  host has no socket to listen to (`blood_ui_watch_fd` in `ui/win/shell_win.c`). Looking on a timer drew the window 20 times a second.
- `ui/soft_raster.inc` keeps the soft shadows it has worked out (`shadow_map`), skips the empty rows around
  a box, and draws in blocks that start at the last box covering them (`covers`), so that fades and slides
  fit a 240 Hz screen.
- `ui/soft_scroll.inc` moves what has scrolled instead of drawing it again: every row of pixels has a fingerprint, rows
  the last picture has at another height are copied, and only the rest is drawn. Not between whole pixels, as at most
  zooms, nor while a box fades as one. Checked by `scripts/tests/scroll`; `UI_SOFT_CHECK=1` draws every frame of
  a running window both ways and says when a pixel differs.
- `ui/soft_raster.inc` keeps two stretched rows of a picture from one row of the window to the next, looks up what lies
  in a row of blocks once, and passes by the pixels a thin line can't reach: the same pixels, in half the time.
- The Linux host holds less memory. `ui/linux/text_linux.c` starts its map of drawn glyphs at 1,024 places and doubles
  it when half full, up to the 16,384 that Blood's copy keeps from the start (393 KB). A font file is opened once
  (`ui/linux/faces_linux.inc`, part of `text_linux.c`) and set to the size wanted before each use, for drawing and
  for measuring alike, where Blood's copy opens it again for every size and twice over, about 100 KB each time.
  It maps the file itself, read-only, so that a window at rest can drop the pages read of it (`ui_faces_rest`).
  The glyph sheet, the lists of glyphs and clips, the pictures of fading layers and X11's picture of the window
  come by the page from the system (`ui/linux/pages_linux.h`) instead of from `malloc`, and those only partly
  written are kept off 2 MB pages: with transparent huge pages set to "always", the first glyph took 2 MB.
  A window that has drawn nothing new for ten seconds rests (`ui_gpu_rest` in `ui/soft_scene.inc`, asked from
  `blood_linux_poll`): it hands freed memory back to the system, with its spare pictures of the window and the block
  X11's changed rows are packed into for sending (kept from frame to frame while it draws), and when nobody sees it (hidden, taken
  off the screen on X11, or on Wayland shown none of its frames, as when minimized) it also lets go of its pictures of the window, its kept shadows and
  Fontconfig's list of fonts (`ui_fonts_rest` in `ui/linux/letters_linux.c`), which every search for a font now loads
  if need be. Seen again it draws all of itself once. A frame the same as the last one doesn't count as drawing, nor does
  one that changes less than a sixteenth of the window (`SMALL_PART`), as the level meter, the song's progress and its
  clock do while music plays: a window that plays music rests too.
  A window holds up to 1,024 pictures instead of 256 (`MAX_IMAGES`), each in pages of its own that go back to the system when it
  is let go. One without see-through pixels, as every cover is, is kept as three bytes a pixel instead of four,
  and as one and a half from 128 pixels square up, with the color of four pixels in one place (`halve_image`)
  (`ui_gpu_upload_image`), and `draw_image` in `ui/soft_raster.inc` has a loop for each kind.
- `Style.whole` fades a box and all that is in it as one finished picture, where Blood fades each part and lets them
  show through each other. The box comes marked (`QUAD_WHOLE`), and `prepare_layers` in `ui/soft_layers.inc` keeps its
  picture for as long as the fade lasts. Only hosts with `CAP_WHOLE_FADES` do it, which is this renderer.
- `ui/soft_raster.inc` draws what lies inside the curve of a round corner the short way too (`corner_inset`), where Blood's copy
  works out every pixel of a row a corner cuts into one by one: all of a circle. The pictures are the same to the byte.
- On Wayland the next frame of a movement is made as soon as the last one has been shown (`frame_done` in
  `ui/linux/wayland_linux.c`). Blood's copy makes them on a timer, at most 120 a second.
- `ui/linux/wayland_linux.c` lets an app draw its own title bar where the desktop draws none, as on GNOME,
  or declines to when asked: moving, minimizing and maximizing the window, and resizing it by its edges
  (`ui.frame_state` and `ui.frame_act` in `ui/window/wayland.blood`).
- A Wayland window's app id is made from the program's file name (`app_id_of` in `ui/linux/wayland_linux.c`), as its
  class on X11 is, where Blood's copy makes it from the title. The program and its launcher entry are called `sanguine`
  while the title is Sanguine, and a desktop ties the two together by that id.
- `ui.set_icon` (`ui/window/wayland.blood`) gives a window its icon on Linux, for a program that isn't installed: by
  `_NET_WM_ICON` on X11 (`x11_set_icon`), and by `xdg_toplevel_icon_v1` where the Wayland compositor has it
  (`wayland_set_icon`; GNOME doesn't). `ui/linux/protocols/xdg-toplevel-icon-v1-*` is `wayland-scanner` 1.26 output.
- `ui/win/shell_win.c` shows the program's own icon, number 1 in its resources, in the title bar and the taskbar, in the
  size each needs (`win_set_icon`). Blood's copy leaves the system's plain icon.
- `ui.frame_state` also says when the system's title bar shows the icon and the name (`titled`, on Windows), and when
  macOS's three buttons lie over what the app draws (`lights`, not in full screen). `ui.frame_act` moves, minimizes and zooms
  a Mac's window too (`blood_linux_frame` in `ui/mac/shell_mac.m` and `ui/win/shell_win.c`).
- A Mac's window lets go of what it doesn't need just now (`ui/mac/rest_mac.inc`). Metal's layer keeps three pictures of the window,
  47 MB for 1248 by 820 points on a Retina screen, for as long as the layer lives. It is now a view of its own over the
  window's (`UiFramesView` in `ui/mac/shell_mac.m`), made when there is something to draw. After ten seconds without anything
  new it goes away, and the window's own layer shows the last picture. While only small things move, as when music plays, the
  layer keeps two. A window nobody sees isn't drawn, and says so (`unseen`). It keeps its layer, with two pictures, as one taken
  away then could stay in memory for good. One that rested before it was minimized keeps its last picture, which the Dock
  shows before the app hears that the window comes back. While its size changes, the pictures grow in steps, as each new size
  takes new ones. The sheet of glyphs in `ui/mac/metal_mac.m` begins at a quarter of its size and grows when it is full.
  Drawing on the processor, as on Linux and Windows, was tried on Retina: scrolling took 54% of a core instead of 15 and was
  uneven.
- A Mac's unified toolbar is put away in full screen (`windowWillEnterFullScreen` in `ui/mac/shell_mac.m`), where it would
  cover the top of what the app draws.
- A window that doesn't open on Wayland tries again, up to five times, before it opens under X11 with the desktop's
  title bar (`ui/linux/shell_linux.c`), and a busy compositor gets two seconds to answer instead of 50 quick asks.
- Tab passes by a node marked `decorative` (`ui/routing/routes.blood`), so the dimmed window around a
  dialog can be clicked without being a stop.
- A frame that differs from the last one only in which part of themselves its lines show, as the level meter's
  do 30 times a second, is not listed again: `lines_moved` in `ui/soft_scene.inc` takes the lines over and
  marks their tiles as changed, when `scene_sig` says that all else is the same. A frame the same as the last
  one is not listed again either. Of a straight line only the stretch between where each end was and is counts as
  changed (`touch_line`), and only those places are drawn again, not the tiles they lie on (`draw_spots`), where the
  picture drawn on holds the last frame, with those that overlap joined into one: a song's progress costs a few pixels
  a frame instead of its whole length.
  It works with fading layers too (`g->listed` keeps the tiles as listed, before the layers are mixed in); a line in a
  layer has the layer's picture drawn again.
- `draw_stroke` in `ui/soft_raster.inc` goes through only the part of a straight line that shows (`line_part`), where
  Blood's copy looks at every pixel of the whole line. The pictures are the same to the byte.
- `ui.canvas.Drift.Sway` is a line that keeps growing and shrinking at 30 frames a second, for the level
  meter. When nothing else moves, `Window.sway` (`ui/window/run.blood`, called from `ui/app/runner.blood`)
  moves such lines in the frame already made instead of making a new one. It stops when none can be seen.
- `ui.canvas.Drift.Run` is a line that fills once and evenly, for the song's progress: moved the same way, 12 times a second.
- `ui.canvas.Drift.Spin` turns an arc the same way, 60 times a second and not with every frame of the screen, and holds still when less motion is asked for.
- `Style.pulse` is a box that keeps fading half of the way to another colour and back, all of them in step, for the shapes that stand in for what is
  still coming. Its quad is marked (`QUAD_PULSE`) and carries both colours. When nothing else moves,
  `Window.sway` changes only the `fill` of those in the frame already made, 10 times a second, and `boxes_pulsed` in
  `ui/soft_scene.inc` takes that over and has only the tiles they lie on drawn again, where the colour comes out another one. It stops when none shows.
- `ui.frame_state` also says when Wayland shows none of the window's frames (`unseen`), when it is minimized on Windows, and when X11 has
  taken the window off the screen (`x11_unmapped` in `ui/linux/x11_linux.c`).
- A clickable part without words, such as an icon, is named for screen readers by what `View.describe` says
  of it (`ui/a11y.blood`). `Scene.a11y_name` (`ui/step.blood`) reads such a name back, for tests, and
  `Scene.described` what was said of any part, for the words beside an icon under the pointer.
- A row of a list that takes a click is named for screen readers as a button is, by its words or by what `View.describe` says
  (`ui/a11y.blood`), and a switch without words of its own by the latter. `View.describe_switch` works on any part that takes
  a click. In Blood's copy such rows have no name, and only a plain button can be a switch.
- A press of the mouse's back or forward button arrives as the key `ui.KeyIn.Back` or `ui.KeyIn.Forward`
  (`UI_KEY_BACK` and `UI_KEY_FORWARD` in `ui/ui_host_abi.h`), from Wayland, X11, macOS and Windows alike. As a
  key it touches nothing under the pointer. Blood's copy ignores these buttons.
- The right mouse button's press and release arrive as `ui.InputKind.Down` and `Up` with `ui.Button.Right`
  (`UI_BUTTON_RIGHT` in `ui/ui_host_abi.h`), from Wayland, X11, macOS and Windows alike, for a view's
  `on_input`. They never click or drag, and do nothing while the left button drags (`ui/step.blood`). The
  Menu key arrives as Shift+F10. Blood's copy drops all three.
- X11 and Windows tell the scene that the pointer has left the window, as Wayland and macOS do.
- Text on Linux shows every script the computer has a font for. `ui/linux/letters_linux.c` finds a face for
  each letter the window's own lacks (by its characters, language and weight, through Fontconfig), puts
  right-to-left text in order, and draws a box for a letter nobody has. `text_linux.c` (drawing) and
  `wgpu_linux.c` (measuring) both use it, in place of a DejaVu Sans that was opened at every size. No face is
  opened until a letter needs it; eight stay open, their files mapped, once for each file however many faces of
  it are open (Noto's CJK file holds all four kinds), and those of one face in a file share HarfBuzz's and
  FreeType's face. A window at rest (`ui_letters_rest`, from `ui_gpu_rest`) closes their FreeType faces, about 1 MB
  each for a CJK one, and drops the pages read of their files; both come back as new letters need them. Names are cut with "..." between whole
  letters. `text_linux.c` also lets such lines draw a little above and below their own height, and
  `shell_linux.c` asks it, through `ui_text_cursor`, where the text cursor stands in them. `ui/package.blood`
  builds the new file. Emoji are in color with the processor renderer (`draw_color_glyph` in `soft_raster.inc`) and in one
  color with the graphics card's. Checked by `scripts/tests/letters`.
- One notch of a mouse wheel scrolls 72 points (`UI_WHEEL_STEP` in `ui/ui_host_abi.h`) instead of 24.
- `Scene.cursor` (`ui/step.blood`) says which cursor belongs to what the pointer is on, for
  `Window.set_cursor`, which now works on X11 too (`x11_set_cursor` in `ui/linux/x11_linux.c`).
- The line around what has the keyboard's focus is one point thick, one point away and green (`FOCUS_LINE` in
  `ui/gpu/encode.blood`), instead of a thicker white one. All that takes the keyboard has it (`has_ring` in `ui/routing/projection.blood`),
  and no longer looks pressed; a field keeps showing it by its `pressed_border`. `Style.focus_gap` says how far away it is, or inside.
  It is drawn after all that is in the part, which can't cover it but for a button's own words (`emit_focus_before`, and the lint
  in `ui/inspect/layout_lint.blood` with it), and follows a round corner that would cut it off, such as a page's under its last
  row (`focus_line_around`).
- Tab stops only where a key does something (`answers_keys` in `ui/routing/projection.blood`): at a field, at what takes a
  click, and at what has a key of its own by `View.on_key`. Blood's copy also stops at all that hears the pointer or can be
  dragged, so a button inside such a part had two stops. A press still gives such a part the focus, and from there Tab goes to
  the stop before or after it (`stop_before` in `ui/step.blood`).
- `View.passed_by` has Tab go past a part that takes a click but whose keys are those of the row it is in (`ui/view.blood`,
  `ui/routing/routes.blood`), which `View.decorative` would hide from screen readers.
- `View.follows` has Tab come to what is in a part right after another one, wherever it is declared (`move_tabs` in
  `ui/routing/routes.blood`, and `followed` in `ui/step.blood` for a press in that part), for the card under the update button.
- `View.one_stop` makes a list one stop of Tab, which comes in at the part the view names (the list itself, where that is to bring
  a row into view first) or else at the first stop, and goes on past the list (`list_of` and `entered` in `ui/step.blood`).
  Left and Right go between the stops of a row (`beside_in_row`), and `Scene.focused_row` says which row has the focus.
  `ui.Cmds` carries both as they are when a message is delivered (`dispatch_prepare`), as several keys can come before the
  window looks at the scene again.
- `Style.inherit_focus` shows a part as under the pointer while the row it is in has the keyboard's focus
  (`resolve_hover_node` in `ui/routing/projection.blood`). In Blood's copy `inherit_hover` never does.
- What is under a still pointer is looked up again whenever the window's contents change, not only when they
  scroll or slide (`Scene.step_finish_ops` in `ui/step.blood`).
- `WindowSpec.zoom_milli` draws everything in the window larger or smaller, from 70% to 160%. Blood's copy goes
  down to 75% and has no such field. On Linux and Windows a document window now keeps its size when
  zoomed, as on macOS, and its least size grows with the zoom but never shrinks below that at 100%. On Linux the
  picture is exactly the window's pixels (`ui_gpu_fit`), and scrolling covers the same distance on screen.
- `ui/gpu/pixels.blood` puts the edges, thin lines and drawings of a zoomed window on whole pixels. At 100% it
  changes nothing.
- On Linux, Ctrl with the key of a 0 counts as Ctrl+0 where the 0 needs Shift, as on French keyboards, and on the
  number pad without Num Lock (`zero_chord` in `ui/linux/shell_linux.c`).
- `ui/linux/memory_linux.c` is new and built by `ui/package.blood`. Before anything is allocated it turns the
  kernel's 2 MB pages off for the window, which otherwise held 2 to 10 MB more wherever the system's setting
  is "always". Programs started by the window keep that, so the engine gives a browser it opens the
  system's setting back (`engine/src/platform/linux/memory.rs`).
  It also fixes glibc's limits: a block of 32 KB or more gets pages of its own, which go back to the system when
  it is freed, and the top of the heap keeps at most 64 KB free. Left alone, glibc raises the first limit to the
  largest block freed so far, and a window that was once made large kept 4 MB of holes in its heap.
- `Runner.extent` (`ui/app/runner.blood`) answers a window's size and whether it has the keyboard without asking the
  display for its scale, as `Runner.window` does. On X11 that question is a dozen round trips to the server.
- On Linux a window with nothing to do sleeps for as long as the runner allows, a minute (`blood_linux_poll` in
  `ui/linux/shell_linux.c`). Blood's copy wakes it every two seconds.
- `ui/linux/shell_linux.c`, with the Wayland and X11 files it includes, is built for size (a `minsize` pragma around its
  functions): it answers events and opens windows, and as fast code it was a third larger for nothing measurable.
- `ui/app/runner.blood` reaches a window where it lies in the runner's list. `Runner.upload_image`, `release_image`,
  `set_cursor` and `read_window` (a block that reads) are new, and `draw` writes the draft while it trades places with
  an empty view (`draw_spare`). Blood's copy takes the window's whole slot, 15 KB, out of the list and puts it back for
  each of these and for every draw. Blocks can be lent a local or a field but not `live[i]` for writing, so
  `with_window` still moves it. Opening a window is its own function (`open_live_slot`), so that `reconcile_windows`,
  run every turn, no longer writes a 61 KB frame.
- A window whose host has no `CAP_A11Y` (Linux, where no screen-reader adapter is on) keeps no accessibility tree:
  `apply_initial_props` (`ui/app/runner.blood`) calls `Access.switch_off` (`ui/a11y.blood`), `reserve_access`
  (`ui/window/reserve.blood`) skips it, and `Access.sync` then builds nothing and only keeps the few fields the step
  compares, set as a full sync sets them. macOS and Windows advertise the cap and are unchanged; so are scenes made
  without a runner, as in tests.
- `ui/linux/wgpu_linux.c` names the font file of each measuring face by a pointer to its path, kept once in
  `g_measure_paths` for as long as the program runs, instead of a 1 KB array in each of 336 places. `g_measure` went
  from 485 to 151 KB of `.bss`.
- A scene's three frames of routes (`FrameData` in `ui/routing/routes.blood`) start with room for 64 of each kind of
  route and grow as they are filled, where Blood's copy gives each of their eight lists room for a route per node,
  again whenever the scene grows (`reserve_frame_data` in `ui/window/reserve.blood`).
- A committed frame (`Shown` in `ui/slab/slab.blood`) keeps each row's style as a place (`style_ix`) in a list of
  styles (`styles`): `commit` (`ui/routing/projection.blood`) copies the declaration's palette there once and adds a
  copy only for a row whose sampled style differs from its entry (a moving opacity or surface, padding, an
  inherited overlay, a changed fade), and for each ghost. Blood's copy keeps a 424-byte `Style` per row in both of
  the frames that take turns, and copies one per row on every commit. `ensure_sidecars`
  (`ui/window/reserve.blood`) reserves room for the palette and a copy for every row and ghost, so the commit still
  allocates nothing. Readers call `Shown.style_at(i)`, or index
  `styles[style_ix[i]]` where they need a copy or write.
- A window that has drawn and painted nothing for ten seconds gives back the room its scene grew into
  (`rest_slot` in `ui/app/runner.blood`, `Scene.shrink_core` in `ui/window/reserve.blood`): the node columns
  `Scene.reserve` grew come back down to what a scene of `max(opening capacity, next power of two of its nodes)`
  reserves, and the draft view and the frame before last, which nothing reads again, are emptied. Only when no
  track, ghost or staged draft is in flight. The runner wakes once for it, ten seconds after the last frame, and
  only while the scene is larger than it opened. Blood's copy keeps a scene sized for the largest window or page
  it ever showed.
- `ui.rest_thread_stack` (`ui/window/memory.blood`, a `shareable extern service MemoryHost`) hands back the pages of
  the calling thread's stack below where it stands (`blood_linux_rest_stack` in `ui/linux/memory_linux.c`, nothing
  in `ui/linux/wayland_stubs.c` elsewhere). Sanguine's cover thread calls it before it waits: decoding a JPEG writes a
  182 KB frame that the thread otherwise keeps.
- Every `package.blood` names its files under `vendor/` instead of `pkg/`.
- A `View` keeps one `ui.canvas.Ctx` and lends it to each of its canvases in turn (`View.lend_pen` in `ui/view.blood`),
  and a `Ctx` keeps its strokes and triangles in lists with room for all of them made once (`ui/canvas.blood`).
  Blood's copy fills and copies 40 KB for every canvas, which was two thirds of the cost of an icon: of building Home
  at 2560x1440, with a hidden play button on every cover, a third.
- Wheel notches that wait in the Linux host's queue are merged into one event when they scroll the same way
  (`push_ring_locked` in `ui/linux/shell_linux.c`), as moves, resizes and ticks already were. Each one would
  build the window again; the frame after them shows the same place.
- A frame that draws more than four blocks of 192 pixels square, as covers fading in while a page of them scrolls, is
  shared out block by block to three more threads (`par_begin` and `par_end` in `ui/soft_threads.inc`, called from
  `ui/soft_scene.inc`). Each block is drawn by the same call as on one thread, into pixels of its own, so the
  picture is the same; the pieces `ui/soft_scroll.inc` draws of a scrolled picture never overlap for that reason.
  The blocks a soft shadow reaches into are drawn by the window's own thread, as each kept shadow is filled in as it
  is drawn; a frame with a fading layer is drawn on one thread. The tables of glyph inks are kept per thread. The
  threads start at the first such frame and end when the window rests (`par_rest`, from `ui_gpu_rest`).
- A pointer's handler is found by building only the way to it (a pruned probe, `begin_probe_draw` in `ui/step.blood`)
  also while something fades or springs (a rebuild for `Cause.Motion`): what was shown was built from the same state.
  Blood's copy builds the whole window for it then, a third of each frame while covers fade in under the wheel.
- `View.until` (`ui/view.blood`, kept as `timed` in `ui/motion/book.blood`) has `draw` run again each frame until a
  moment on the host's clock, for motion that `draw` works out itself instead of asking for a spring.
- In a `View.list` a spacer with a negative fixed height moves what comes after it up (`grow_h` in
  `ui/slab/layout.blood`), so that rows on their way to other places can lie over each other. Blood's copy takes it as 0.
- Text that moves stays on whole pixels (`flush_with_flags` in `ui/window/shell.blood`). Blood's copy lets go of them while
  anything animates, which put the letters of every moving row half a pixel off.
- `Scene.pointer_at` and `Scene.control_at` (`ui/routing/routes.blood`) say where the pointer is and what it would be on
  somewhere else, for loading the page behind a link that it is about to reach.
- A see-through picture stretched to at least four of the window's pixels for each of its own both ways, as the light behind
  a page's header is, is drawn by `draw_light` in `ui/soft_raster.inc`: mixed in sRGB, its colours by their opacity before
  they are stretched, and with grain of about one shade over it (`grain_at`). Between two dark colours lie so few
  shades that each would show as a ring. The grain is told from the picture's corner, so it moves with it, and there
  is none where the picture is clear. The graphics-card renderers don't do it.
- `WindowSpec.read_cut` has any line of words that is cut short with "..." slide to its end and back while the pointer rests
  on it (`ui/window/read.blood`, called from `present_slot` and `advance_step` in `ui/app/runner.blood`). No view declares
  it: `Scene.words_at` finds the topmost words under the pointer after a turn in which the pointer moved or a frame was
  made, and their run is moved in the frame already encoded, as `Window.sway` does with lines, so neither `draw` nor the
  layout runs. A button over the end of the words takes room from them. It doesn't start by a key (`Ephemera.keyed`), nor
  while something is dragged or motion is reduced. Such a run has a `TextRun.fade_y` below zero (`ui_run_slides` in
  `ui/ui_clips.h`): all of it is laid out, from its right end where it is written from there, on whole pixels, and its letters
  fade themselves at the edges, pixel by pixel in `ui/soft_raster.inc` (`side_fade`, told by corners below zero in its clip)
  and letter by letter on macOS and Windows (`ui_slide_fade`), whose shaders are compiled ahead. The Vulkan renderer cuts
  them off without a fade.
- A picture can fill its box and keep its shape: `ImageAt.shape` is how wide it is for its height, and `emit_images_before`
  (`ui/gpu/encode.blood`) draws it over the box's middle, or with `whole` puts all of it in the box. With `cut` the
  box and its round corners cut it off. For the background pictures of themes. Without a shape it is stretched, as before.
- `StrokeInst.inked` (`ui/gpu/abi.blood`) gives a line another colour and leaves it as opaque as it was, for a theme that
  colours an icon after it was drawn.
- `Decl.focus_ink` is the colour of the line around what has the keyboard, where a theme has other colours.
- `Decl.pins` lays a node over another by its sides once that has its place (`place_pins` in `ui/slab/layout.blood`, called after
  both layouts). It is declared with no size and leaves no gap there. Pictures and words that someone puts
  anywhere in the window lie that way. A part of the window with pins isn't kept from one frame to the next (`ui/slab/memo.blood`).
- `PointerCursor` has `Move`, `ResizeNWSE` and `ResizeNESW` on every system. On Linux and macOS the first is an open hand.
