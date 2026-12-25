# Task 7-suggest

Your part is the suggestion list under the search field.

First run `git switch -c redesign/07-suggest feat/redesign`. Then read `redesign/BRIEF.md` in full and follow it. Then read "The idea", "Tokens", "Motion" and "Phase 7" in `redesign/PLAN.md`, and picture 2 in `redesign/shots/` ("Typing in search"). `redesign/components.html` has exact sizes and CSS.

You own: `src/macos/ui/topbar.rs`, a new `src/macos/ui/suggestions.rs`, `src/suggest.rs`, a small accessor in `src/app.rs`, the wiring in `src/macos/ui.rs`, and a new step in `src/macos/selftest.rs`. Other agents are changing `player_bar.rs`, `now_playing.rs`, `main_panel.rs`, `rows.rs`, `home.rs`, `sheets.rs`, the message strings in `app.rs`, and the toast and progress wiring in `ui.rs` right now. Keep your edits in the shared files small and away from those.

`src/suggest.rs` already does the matching: `suggest(query, playlists, loaded_playlists)`. Pass it `self.playlists()` and the contents of `playlist_cache`, borrowed. Do not copy playlists on each key.

Do this:
1. Typing shows a list under the field on the raised colour with a hairline border and 8 pt corners. The first row is always `Search YouTube Music for "..."`. Then up to 4 songs, then up to 4 playlists, each with a small cover, the matched part of the title in ink and the rest in ink2, as in the picture.
2. Focusing an empty field shows the first 4 playlists and no search row. If there are none, show nothing.
3. The app focuses the search field at launch. The list must not open on its own at launch. It opens on typing, a click in the field, or the Down arrow.
4. Return with no row chosen runs the search as today. Down and Up move through the rows and wrap. Return on a song plays it, and on a playlist opens it, through messages that already exist. Esc closes the list and keeps the text. A second Esc does what Esc does today. Tab closes it and moves on. A click outside closes it.
5. `/` focuses the field when no text field has focus. Space keeps doing what it does today.
6. No network request per key and no delay. Measure `suggest` over 5,000 songs in a test build and report it.
7. The list lies over the content and never moves it. `layout_all` resets every view frame on each render, so place the list there, not once. A render while it is open must not close it, move the choice or steal focus. It must follow the field when the window or the sidebar is resized, and stay inside the window at 860x640.
8. It must work without a mouse and with VoiceOver: the rows are read as a list with a position, and moving through them is announced while focus stays in the field. Give the list the id `search.suggestions` and the rows `search.suggestion.<n>`.
9. Fix one gap in the matcher. Typing `dont` must find "Don't Stop", with straight or curly apostrophes, and `don't` must keep working. Add tests.
10. No open or close animation. A later task adds it.

Add a self-test step with fixtures: type, check the rows, move down, press Return, and check what opened. Take one screenshot with a query and one with an empty field.

Done when the self-test passes apart from the playback failure the brief describes, and you have compared both screenshots with picture 2.
