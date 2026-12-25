# yt-rust redesign plan

Two references. When this plan disagrees with them, follow them.

- [components.html](components.html) shows every screen and every component in each state, in dark and light.
- [preview.html](preview.html) is the same design as a working window. Use it for movement and behaviour.

Status: being built on `feat/redesign`, on top of the open performance PRs 16 to 19. Agents follow [BRIEF.md](BRIEF.md). Pictures of every mockup are in [shots](shots).

## The idea

**Colour means sound.** The app is black, white and grey. The only colour comes from the cover of the song that is playing, and it appears only while sound is coming out. Pause, and it drains away.

Rules that follow from it:

- One canvas. No floating panels, no cards. Hairlines and spacing separate things.
- The accent marks only what is playing: the playhead, the current title, the equalizer. Buttons, selection, focus and links use ink.
- Movement explains where something went or came from. Nothing moves for decoration.
- Messages appear next to the song they are about. Nothing covers the list.

## Tokens

| Token | Dark | Light |
|---|---|---|
| canvas | `#0f0f0e` | `#fbfbf9` |
| raised (menus, sheets, suggestions) | `#1b1b19` | `#ffffff` |
| ink | `#edece9` | `#171715` |
| ink2 (secondary text) | `#9b9992` | `#5f5d57` |
| ink3 (disabled controls only) | `#66645e` | `#98968f` |
| hairline | ink 10% | ink 11% |
| hover | ink 5.5% | ink 4.5% |
| selection | ink 12% | ink 9% |
| lit (sampled accent) | OKLab L .80, chroma .06 to .13 | OKLab L .50, chroma .06 to .13 |
| room (listening view fill) | OKLab L .23, chroma at most .05 | OKLab L .91, chroma at most .04 |

Lowest text contrast measured on 21 real covers: 5.0 dark, 4.5 light. `ink3` measures about 3, so never use it for text people need to read.

Increase Contrast: ink2 becomes ink and the hairline becomes ink 30%.

**Type.** Inter and Inter Display, already bundled. Room title 40, page title 32, section 15 semibold, body 13, meta 12 and 11. Times use tabular digits.

**Sizes.** Sidebar 208, rail 76, toolbar 48, player strip 64, queue column 296, song row 40, Home row 52, queue row 46. Corners: small covers 3, large covers 4, rows and buttons 6, raised surfaces 8.

**Breakpoints**, by the width of the main column: Home has two columns from 720. At 600 and below, the album column hides, the header cover is 96 and the page title is 26.

## Motion

| What | How | Reduce Motion |
|---|---|---|
| Hover, press | 120 ms ease-out | same |
| Page and list content | 220 ms, `cubic-bezier(.2,.8,.2,1)` | 120 ms fade |
| Sidebar, queue column | spring, response .42 s, damping .82 | instant |
| Row highlight, queue rows making room | same spring, response .22 s | instant |
| Cover to room and back | same spring, reversible mid-flight | 120 ms fade |
| Cover on next / previous | slides toward the direction of travel | fade |
| Accent change, pause drain | 600 ms cross-fade | instant |
| Play / pause glyph | path morph, 180 ms | instant |
| Equalizer | the Core Animation loop from PR 18, settles to dots on pause | the speaker symbol from PR 18 |

With Reduce Motion the preview is simply instant. The app should use the fades listed above.

As a `CASpringAnimation` with mass 1: stiffness 224 and damping 24.5 for .42 s, stiffness 816 and damping 47 for .22 s.

**The constraint that shapes the code.** `Ui::render` calls `layout_all` on every render ([ui.rs:1504](../src/macos/ui.rs)) and that resets every view frame. An animated view frame would snap. So:

- Animate free-standing `CALayer`s in an overlay, never view frames.
- Sidebar and queue widths are the exception. Tween the numbers passed to `compute_split_widths` ([ui.rs:70](../src/macos/ui.rs)).
- Start each animation from `presentationLayer`, so an interrupted one continues from where it is on screen.

[appkit-spike.rs](appkit-spike.rs) has a compiling example of each AppKit call this needs, at the versions in `Cargo.lock`. The spring and the light/dark colour were also run. The rest only compiled.

## Phases

One branch per phase, merged locally into `feat/redesign`. It goes to `main` once at the end, so `main` never shows a half-changed app. Order: 1, 2, then 3 and 4 side by side, 3b after 3, then 5, 6, 7, 8.

Every phase ends with the same check: `cargo test --locked`, then `Scripts/vm-selftest.sh` in the guest, then compare the guest screenshots with the mockups in `components.html`. Never test on the host desktop.

Keep every accessibility id unless a phase says otherwise. The self-test finds views by id.

### 1. Tokens

Files: `ui/theme.rs`, call sites that use the red accent.

- Replace the colour functions with the tokens above, as dynamic `NSColor`s that hold both appearances. Keep the app forced to dark until phase 8.
- `color_accent*` returns ink for now. Pills become solid ink with canvas text.
- Collapse the many greys. `base` and `surface` become canvas. `elevated`, `dialog_bg` and `popover_bg` become raised. `highlight`, `tile_bg` and `control_bg` become hover.

Done when: no hue remains outside covers and channel avatars. Error text uses ink with a small warning icon, not red.

### 2. Window shell

Files: `ui.rs`, `ui/topbar.rs`, `ui/library.rs`, `ui/main_panel.rs` (outer frame), `ui/player_bar.rs` (outer frame).

- Remove panel gaps, rounding and backgrounds. Draw hairlines.
- Sidebar runs the full height, under the traffic lights. It holds Home, playlists with 20 pt covers, and the account at the bottom (`topbar.home` and `topbar.account` move here).
- The main column gets a 48 pt toolbar: back, search, and the page title with a play button once the header scrolls away.
- Signed out: one line of text and one Connect button. Today there are two.
- Rail width goes from 72 to 76 so the real traffic lights fit.

Self-test: the rail check allows 80 and still passes. Its message says 72.

### 3. Rows, headers, Home

Files: `ui/main_panel.rs`, `ui/main_panel/rows.rs`, `ui/home.rs`, `ui/library.rs`.

- Song rows are one 40 pt line: number, 28 pt cover, title, artist, album, add, time.
- Page header: 128 pt cover, title, one line of facts, Play and Shuffle.
- Home: Quick picks and Trending as two columns of plain rows, one column when narrow. The number of rows fills the window. No cards or shelves.
- Search matches become two quiet rows with covers. Keep `search.match.<n>`.
- Each table gets one highlight layer that glides between rows. Delete the per-row `hovered` cells and `set_hovered`. A stuck hover can then not happen, because there is only one.

### 3b. Dialogs, pickers and page states

Files: `ui/sheets.rs`, `ui/main_panel.rs` (state card, banner, footer), `ui/library.rs` (account states).

- Dialogs (new playlist, remove, disconnect) are 360 wide on the raised colour, with one solid button. A failed create keeps the name and says so under the field.
- Add to playlist shows the filter only when there are more than 8 playlists. New playlist is always the last item.
- Menus stay native `NSMenu`s. Drop their icons, and keep the item order in `components.html`.
- Loading shows still grey shapes where the rows will be, after 250 ms. It replaces the spinner card.
- Offline, not found and empty states are a short line, a sentence and at most one button, aligned left. Drop the large symbols.
- The banner is one line between hairlines, under the toolbar.
- The six account states in the sidebar share one layout: a line of text and one button.

Self-test: keep the ids. It checks some of the current wording, so change those expectations in the same commit.

### 4. Player strip and the seam

Files: `ui/player_bar.rs`, `ui/main_panel.rs` (delete toast), `ui.rs`, `ui/now_playing.rs` (notice logic moves out).

- The hairline above the strip is the playhead, full width. It thickens on hover, shows the time under the pointer, and drags to seek. While buffering, a short segment sweeps along it. The fill is a layer with one linear animation that ends when the song does, so it moves smoothly with no app wakeups. Restart it only on play, pause, seek, song change, resize, or when it is more than half a second out. Keep it an accessible slider with `transport.seek`; arrow keys move 5 s.
- The volume slider appears when the pointer is over the speaker.
- "Added to Drive", "Playing next" and "Added to queue" replace the artist line for 2.2 s. Delete the toast view and timer. Keep the id `toast` on that line while it shows a message, and keep the VoiceOver announcement.
- "Can't play this song" stays on that line with Skip and Open on YouTube beside it, until the song changes. Move `player.notice`, `.title`, `.skip` and `.youtube` here.

### 5. Motion, accent, equalizer

Files: new `ui/motion.rs`, new `ui/accent.rs`, `ui/theme.rs` (`EqualizerView`), `ui/art.rs`. PR 18 already added `objc2-quartz-core`.

- `accent.rs`: port [accent.py](accent.py) as a pure function from 32x32 pixels to `Option<Accent>`. `None` means a grey cover, which uses ink. Run it once per cover, off the main thread, and cache by video id.
- `motion.rs`: the spring, the curves, the overlay and the Reduce Motion switch, in one place.
- The equalizer keeps PR 18's Core Animation loop. It takes the accent colour and settles to dots on pause. Live audio levels are dropped, because redrawing bars from them would undo that PR's CPU saving.

Tests: accent on a red, a grey, a black and a letterboxed image.
Check: idle CPU while paused is no higher than before.

### 6. The room and the queue column

Files: `app.rs`, `queue.rs`, `ui/now_playing.rs` (split into `ui/room.rs` and `ui/queue_column.rs`), `ui/player_bar.rs`, `ui.rs`, `selftest.rs`.

- **Room.** Clicking the strip cover (new id `bar.artwork`) flies it to a full view filled with the cover's own colour: title, artist, album and codec, add, up next. Esc, X or the big cover closes it. It keeps `player.pane`, `player.artwork`, `player.title`, `player.subtitle`, `player.quality` and `player.close`. ⌥⌘P opens it.
- **Queue.** A 296 pt column on the right, toggled from the strip (`bar.playerToggle`) and by ⌥⌘U, the shortcut Apple Music uses. Drag to reorder, remove on hover or with ⌫.
- State: `player.column_visible` becomes `queue_open`, and `room_open` is new. Delete `ensure_player_column_visible` and its calls. Playing a song opens nothing. That rule existed for the YouTube video embed, which is gone.
- Delete `should_pause_for_video` in `sheets.rs` for the same reason.
- `Queue::move_entry(id, to_index)`: works by entry id, so duplicates are safe. The current song, history and shuffle state do not change.

Tests: move up, down, to the same place, past the current song, with duplicates, with shuffle on. Update the `column_visible` tests in `app.rs`.
Self-test: after a double-click nothing opens. Click `bar.artwork` and wait for `player.pane`. Artwork is still a square of at least 160 at 860x640.

### 7. Suggestions while typing

Files: `ui/topbar.rs`, new `ui/suggest.rs`, `app.rs`.

- Typing shows up to 4 songs and 4 playlists that match, from playlists already loaded in memory. No network request per key.
- Focusing an empty field shows the first 4 playlists.
- The first row is always "Search YouTube Music for ...". Return runs it, as today. Arrow keys move, Esc closes. `/` also focuses the field.

Tests: matching ignores case and accents, the limits hold, and an empty field gives playlists only.

### 8. Light appearance and docs

Files: `ui.rs` (stop forcing dark), `ui/theme.rs`, `UI-DESIGN.md`, `ARCHITECTURE.md`, `UI-PREVIEW.html`.

- Follow the system. Redraw anything with cached layer contents in `viewDidChangeEffectiveAppearance`.
- Rewrite `UI-DESIGN.md` for this design. Delete `UI-PREVIEW.html` and this folder.

Check: a full self-test run in each appearance.

## What this reverses in the old spec

`UI-DESIGN.md` lists these as non-goals: a light theme, queue reordering, and search as you type. This plan does the first two, and a local-only version of the third. It also drops the red accent, the toast, and the rule that playing opens the Now Playing panel.

## Risks

| Risk | Answer |
|---|---|
| `layout_all` cancels an animation | Overlay layers only. Phase 5 adds a self-test that renders during a flight. |
| Traffic lights jump back on resize or full screen | Reposition them in the window delegate's resize and full-screen callbacks. |
| Accent is wrong on a strange cover | Contrast is fixed by lightness, so text stays readable. Grey covers fall back to ink. |
| The room and queue split touches a 1,638-line file | Phase 6 starts with a move-only commit, then changes behaviour. |
| Other branches change the same views | Rebase `feat/redesign` onto `main` before each phase. |
