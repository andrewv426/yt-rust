# Task 4-strip

Your part is the player strip at the bottom of the window and the seam above it, which is the playhead.

First run `git switch -c redesign/04-strip feat/redesign`. Then read `redesign/BRIEF.md` in full and follow it. Then read "The idea", "Tokens", "Motion" and "Phase 4" in `redesign/PLAN.md`, and pictures 1 and 6 in `redesign/shots/`. Picture 6 shows the strip in every state. `redesign/components.html` has exact sizes and CSS.

You own: `src/macos/ui/player_bar.rs`, the notice code in `src/macos/ui/now_playing.rs`, the toast code in `src/macos/ui/main_panel.rs`, the toast and progress wiring and `PLAYER_BAR_H` in `src/macos/ui.rs`, and matching expectations in `src/macos/selftest.rs`. Two other agents are working right now. One owns the rest of `ui.rs`, `topbar.rs` and `library.rs`. The other owns the rest of `main_panel.rs`, `rows.rs` and `home.rs`. Touch only the toast lines there, so the merges stay small.

Do this:
1. The strip is 64 pt on the canvas, laid out as in picture 6. Nothing playing: controls are ink3 and the song area is empty.
2. The hairline above the strip is the playhead, full width. It thickens on hover, shows the time under the pointer, and drags to seek. Give it a comfortable hit area even though it is thin.
3. The fill is a `CALayer` with one linear Core Animation that ends when the song does. No timer, no display link. Restart it only on play, pause, seek, song change, resize, or when it is more than half a second from the real position. Test the decision of when to restart as a pure function.
4. While buffering, a short segment sweeps along the seam, also with Core Animation. With Reduce Motion it is a still, dimmed line. It must stop when the window is hidden or playback starts.
5. The seam stays an accessible slider with the id `transport.seek`, a spoken position, and arrow keys that move 5 s. It must be reachable by Tab.
6. The volume slider appears when the pointer is over the speaker or the slider has keyboard focus. The mouse wheel over the speaker changes volume.
7. "Added to Drive", "Playing next" and "Added to queue" replace the artist line for 2.2 s, then it returns. Delete the toast view and its timer from `main_panel.rs`. Keep the id `toast` on that line while it shows a message, and keep the VoiceOver announcement. If nothing is playing, the message still shows in the strip.
8. "Can't play this song" stays on that line with Skip and Open on YouTube beside it until the song changes. Move `player.notice`, `player.notice.title`, `player.notice.skip` and `player.notice.youtube` here, using the exact ids you find in the code.
9. The strip wording follows the picture. Whole words, straight quotes, no em dashes.

Colour comes from the theme functions. The accent is plain ink for now. Read the seam's fill colour from one place, so a later task can give it the cover's colour.

Done when the VM self-test passes except for the playback failure the brief describes, and you have compared its screenshots with picture 6. Then check idle CPU inside the VM while the seam animation runs and while it is stopped, against `feat/redesign`. The guest may not be able to load audio, so drive the seam from a test hook or a fixture if you must, and say so. Report both numbers and how you measured them. It must not be higher.
