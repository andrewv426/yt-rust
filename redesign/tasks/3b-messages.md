# Task 3b-messages

Your part is the rest of the dialog text, and proof of how the dialogs look.

First run `git switch -c redesign/03b-messages feat/redesign`. That branch already contains your dialog work and the new colours. Then read `redesign/BRIEF.md` again. The build folder rule and the self-test note changed since you started.

You own: user-facing message strings in `src/app.rs` and `src/macos/runtime/workers.rs`, the unit tests that check them, `src/macos/ui/sheets.rs`, and the dialog steps in `src/macos/selftest.rs`. Three other agents are changing `ui.rs`, `topbar.rs`, `library.rs`, `player_bar.rs`, `now_playing.rs`, `main_panel.rs`, `rows.rs` and `home.rs` right now. Do not touch those.

1. Messages.
- Run the unslop skill again, on every string in those two files that a person can see or hear. Start with the ones the New playlist dialog shows when a create fails, then the banners and the announcements.
- Known problems: curly apostrophes and quotes, the em dash in "The playlist was reloaded — check it before trying again.", passives such as "daily request limit was reached", a missing article in "Couldn't create playlist", and a raw error in parentheses in `workers.rs`. Do not show a raw error to the user. Send it to the log if it is not there already.
- Say what happened, then what to do. At most two short sentences. Keep the facts exact. When the app does not know whether a change went through, the text must still say so.
- Use the same words as the dialogs. Change text only, not when a message appears.
- Report a before and after table with the unslop rule for each change.

2. Pictures.
- The self-test never photographs a dialog. Add one screenshot each of: New playlist, New playlist with an error under the field, Remove, Disconnect, Add to playlist with 8 or fewer playlists, and Add to playlist with more than 8 including the filter. Use fixtures. Never use a real account.
- The picker is a popover and Remove is a native sheet, so each has its own window. Capture what the user would see. If the capture helper cannot do that, extend it.
- Keep the added time small.
- Open every picture and compare it with `redesign/shots/2-*.png`, `3-*.png` and `8-*.png` for spacing, alignment, type size, contrast, focus and clipped text. Fix what is wrong in `sheets.rs` and take the pictures again. List each difference you found and what you did.

Done when the self-test passes apart from the playback failure the brief describes, and you have looked at all six pictures.
