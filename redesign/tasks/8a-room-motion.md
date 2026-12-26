# Task 8a-room-motion

The cover flies between the strip and the listening room, and slides when the song changes.

First run `git switch -c redesign/08a-room-motion feat/redesign`. Then read `redesign/BRIEF.md` in full and follow it. Then read "Motion" in `redesign/PLAN.md`, the functions `stage`, `room` and `now` in `redesign/components.html` (lines 385 to 442), and `src/macos/ui/motion.rs`.

You own: `src/macos/ui/room.rs`, `src/macos/ui/player_bar.rs`, a new `src/macos/ui/flight.rs`, and new helpers at the end of `src/macos/ui/motion.rs`. In `src/macos/ui.rs` you may edit only `render` where `room_open_changed` is handled, and add a field to `Ui`. Another agent owns the rest of `ui.rs`, `queue_column.rs`, `main_panel.rs`, `home.rs` and `suggestions.rs`.

Do this:
1. **Flight.** Opening the room flies the cover from `bar.artwork` to `player.artwork`. Closing flies it back. Use one free-standing `CALayer` above everything in the window's root view. Its contents are the cover image that is on screen now, and later the large one when it loads. Animate `position` and `bounds` with `motion::panel_spring`, and the corner radius from 3 to 4. Both real covers are hidden while it flies and shown when it lands. Hide them with layer opacity, not `setHidden`, so focus, VoiceOver and layout do not change.
2. **Turn round.** Esc in the middle of an opening flight turns it round from where it is on screen. The same goes for opening again during a closing flight. Take the start from `presentationLayer`. A late completion from the earlier flight must do nothing, so give each flight a number.
3. **The page around it.** When opening, the sidebar, main column and queue fade out over 100 ms, the room's fill fades in over 200 ms, and the text block fades in and rises 10 pt over 260 ms after a 130 ms delay. When closing, the reverse, without the delay. `Ui::render` hides the sidebar and main column at once today. Keep that, because nothing under the room may take clicks or focus. For the fade, put a snapshot layer of the leaving side in the overlay instead of delaying the hide.
4. **Resize in mid-flight.** If the window changes size while the cover flies, retarget to the new place. Do not leave a stray layer behind.
5. **Next and previous.** In the strip the new cover slides in from the direction of travel over the old one, 40 pt, with the 0.42 s spring, clipped to the cover's square. In the room it slides 28 pt and fades, and the title block fades and rises 6 pt over 220 ms. Next, and a song that ends by itself, move left. Previous moves right. A jump in the queue moves by whether the new song is later or earlier. Playing something new has no direction and fades. Put the choice of direction in a pure function with tests.
6. **Reduce Motion.** No flight and no slide. Everything is a 120 ms fade.

Rules that matter here:
- `layout_all` runs on every render and resets view frames. Your layers must not depend on a view frame staying put, and a render in mid-flight must not end the flight. Test that: start a flight, resize by 1 pt and back, and check that the animation is still there.
- Nothing may run once the flight is over. No timers. Use the transaction's completion block.
- Do not load a larger image just for the flight.

Self-test: add one step after "listening room, queue column, and keyboard reorder". Use `fixtures` and the solid red cover from `write_solid_png`. Take a picture 150 ms into the opening flight and one after it lands. Check that the flight layer exists in the first and is gone in the second, that Esc in mid-flight ends with the room closed and both covers visible, and that ten fast open and close messages in a row leave no layer behind. Number pictures from 40.

Report what you could not judge from still pictures.
