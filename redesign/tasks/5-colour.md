# Task 5-colour

Your part is the one colour in the app. It comes from the cover of the playing song and shows only while sound comes out.

First run `git switch -c redesign/05-colour feat/redesign`. Then read `redesign/BRIEF.md` in full and follow it. Then read "The idea", "Tokens", "Motion" and "Phase 5" in `redesign/PLAN.md`, and pictures 1, 6 and 7 in `redesign/shots/`. `redesign/components.html` has exact sizes and CSS.

You own: `src/macos/ui/accent.rs`, `src/macos/ui/theme.rs`, `src/macos/ui/art.rs`, a new `src/macos/ui/motion.rs`, `src/macos/ui/highlight.rs`, and the places that read the accent colour. Another agent is splitting `now_playing.rs` into a room and a queue column and is changing player state in `app.rs` and layout in `ui.rs`. Others are finishing page states, dialogs and suggestions. Keep your edits in those files to a line or two.

Do this:
1. When a song becomes current, sample its cover with `accent::image_to_rgba32` and `accent::sample_accent`. Do it once per song, off the main thread where AppKit allows it, and cache by video id with a small limit. Use a small image. Do not download a second copy if a usable one is in the cache. A late result for an earlier song is dropped.
2. One source of truth for the colour: playing gives the sampled accent, everything else gives ink. Paused, stopped, buffering at the start, a grey cover and a missing cover are all ink. Put the choice in a pure function with tests.
3. Only these use it: the seam's fill, the title of the playing song in lists, the queue and the strip, the equalizer, and the dot under shuffle and repeat when they are on. Buttons, links, selection and focus stay ink. The room's background uses `room_dark` or `room_light`, through one function that the room agent will call.
4. The colour cross-fades over 600 ms when the song changes, and drains to ink over 600 ms on pause. With Reduce Motion it changes at once. Animate layers with Core Animation. Text that cannot animate may change at once. No timers.
5. The equalizer keeps PR 18's Core Animation loop. On pause the bars settle to three dots, and on play they grow back from the dots. With Reduce Motion it stays the still symbol from PR 18.
6. `motion.rs` holds the two springs, the curve, the durations and the Reduce Motion check in one place, with small helpers that start from the presentation layer. Move the copies in `highlight.rs` into it.
7. Play and pause morph into each other over 180 ms as in the plan. With Reduce Motion they swap.
8. The focus ring is ink, 2 pt, with a small gap, on every control. The system's blue ring still shows on the round icon buttons today.
9. Each colour is a dynamic `NSColor` with a dark and a light value. The light appearance comes later, but both values must be right now.

Tests: the pure choice in 2, the late result in 1, and the cache limit. For the pictures, use fixture covers bundled with the tests or drawn in code, because the guest cannot load real ones: one red, one blue, one grey. Take a self-test screenshot of each playing, and of one paused. If the guest cannot reach the playing state, drive the view state from the fixture and say so.

Done when the self-test passes apart from the playback failure the brief describes, you have compared the screenshots with the pictures, and idle CPU while paused is no higher than on `feat/redesign`. Report both numbers and how you measured them.
