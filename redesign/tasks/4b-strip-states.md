# Task 4b-strip-states

The player strip from `4-strip.md` is merged. Nobody has seen it playing, paused, seeking or with the volume open, because the guest cannot reach YouTube's audio servers. Your part is to make the self-test show those states without the network, look at them, and fix what is wrong.

First run `git switch -c redesign/04b-strip-states feat/redesign`. Then read `redesign/BRIEF.md` in full and follow it. Then read `redesign/tasks/4-strip.md` and picture 6 in `redesign/shots/`.

You own: `src/macos/ui/player_bar.rs`, and in `src/macos/selftest.rs` and `src/macos/selftest/` one new step and one new helper. Another agent is changing the cover and the queue button in `player_bar.rs`, and a third is changing where its colour comes from. Keep your edits there small.

Do this:
1. Add a helper that puts the player in a given state by dispatching the same messages the audio worker causes (see `player_event_message` in `src/macos/runtime.rs`), with a fixture song and the current generation. It must not start a real download, and real audio events for an earlier generation must not undo it. Commit this helper first, by itself. The colour and motion tasks will use it.
2. Add the step "player strip states". Screenshot each state at 860x640: playing at 1:14 of 4:03, paused, buffering, pointer on the seam with its time, volume open, a message, shuffle and repeat on, a song that cannot play, and a very long title and artist. Name them `strip-<state>.png`.
3. In the same step check behaviour, not only pictures. The seam's width moves while playing and stands still while paused. A click at half of the seam sends a seek to half the song. Left and right arrows on the focused seam move 5 s. Tab reaches the seam and the volume slider. The message goes away and the artist comes back. Wheel over the speaker changes the volume.
   When you send a synthetic mouse-down, post its mouse-up first. Without it AppKit waits forever and the whole VM run freezes.
4. Compare each picture with picture 6 and fix the differences in `player_bar.rs`.
5. Measure idle CPU in the guest, playing with the window visible and paused, over 20 s each, on your branch and on `origin/main`. Use the app's CPU time (`ps -o time=`), take three samples of each, and report every sample. Your earlier script for this had two bugs, so check first that the app is in the state you think it is.

Done when the self-test passes apart from the playback failure the brief describes, and every state matches picture 6 or you say why not.
