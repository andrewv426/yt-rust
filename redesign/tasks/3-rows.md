# Task 3-rows

Your part is what fills the main column: song rows, page headers, search matches and Home.

First run `git switch -c redesign/03-rows feat/redesign`. Then read `redesign/BRIEF.md` in full and follow it. Then read "The idea", "Tokens", "Motion" and "Phase 3" in `redesign/PLAN.md`, and pictures 1, 2, 4 and 7 in `redesign/shots/`. Picture 7 shows rows, headers and buttons in every state. `redesign/components.html` has exact sizes and CSS.

You own: `src/macos/ui/main_panel.rs`, `src/macos/ui/main_panel/rows.rs`, `src/macos/ui/home.rs`, a new `src/macos/ui/highlight.rs`, and matching expectations in `src/macos/selftest.rs`. Two other agents are working right now. One moves the back button out of `main_panel.rs` into a new toolbar. The other deletes the toast from `main_panel.rs`. Leave those two things alone, and do not move code around them, so the merges stay small. Do not split or reorder the file.

Do this:
1. Song rows are one 40 pt line: number, 28 pt cover, title, artist, album, add, time. Artist and album stay links with their ids. On hover the number becomes a play button and the add button appears. Artist gets its own column. When space runs out, the album hides first (main column at 600 and below), then the title and the artist shorten.
2. The playing row shows the equalizer in place of its number, and its title uses the accent function. Selected, unavailable and focused states follow picture 7.
3. The page header has a 128 pt cover, the title, one line of facts, then Play and Shuffle. Shuffle starts the list with shuffle on, through the messages that already exist. The header scrolls with the list. At 600 and below, the cover is 96 and the title 26.
4. Home is Quick picks and Trending as two columns of plain 52 pt rows, one column below 720. The number of rows fills the window. No cards, shelves or videos. The user has rejected those before.
5. The search matches (artist and album) become two quiet rows with covers above the songs. Keep `search.match.<n>`.
6. `highlight.rs` is one reusable layer per table that glides between rows with the plan's fast spring. It sits behind the row contents and follows the pointer, scrolling, row changes and keyboard selection. With Reduce Motion it jumps. Use it for the track table and delete that table's per-row `hovered` cells and `set_hovered`. A hover can then not stick. Keep its interface small: the library and queue tables will use it next. Animate the layer only, never a view frame.
7. Drop the icons from the native menus. Keep the item order in `components.html`.

Playlists can hold thousands of songs. Keep row reuse, the small artwork requests and the row-diff updates exactly as effective as they are. Do not call `reloadData` where the code now updates single rows.

Page states (loading, offline, empty, banner, footer) come later. They must still work.

Done when the VM self-test passes and you have compared the search, artist, playlist, minimum-size and Home screenshots with the pictures.
