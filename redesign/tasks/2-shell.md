# Task 2-shell

Your part is the window shell: the frame everything else sits in.

First run `git switch -c redesign/02-shell feat/redesign`. Then read `redesign/BRIEF.md` in full and follow it. Then read "The idea", "Tokens" and "Phase 2" in `redesign/PLAN.md`, and pictures 1, 2, 3, 4 and 8 in `redesign/shots/`. `redesign/components.html` has exact sizes and CSS.

You own: `src/macos/ui.rs`, `src/macos/ui/topbar.rs`, `src/macos/ui/library.rs`, and matching expectations in `src/macos/selftest.rs`. Two other agents are working right now. One owns `player_bar.rs` and `now_playing.rs`, and the constant `PLAYER_BAR_H` with its layout line in `ui.rs`. The other owns `main_panel.rs`, `main_panel/rows.rs` and `home.rs`.

Do this:
1. One canvas. No gaps between panes, no rounded panes, no pane backgrounds. A one-point hairline separates the sidebar, the main column and the player column. The divider stays easy to grab: keep an invisible drag area of about 8 pt.
2. The sidebar runs the full height of the window above the player strip, under the traffic lights. Default width 208, rail width 76, so the three real traffic lights fit in the rail. Adjust `compute_split_widths`, its limits and its tests. A width saved by the old version must not open wrong.
3. The sidebar holds Home, then the playlists with 20 pt covers, then the account at the bottom. `topbar.home` and `topbar.account` move here and keep their ids. In the rail, each shows its icon or cover with a tooltip.
4. Signed out: one line of text and one Connect button. Today there are two, `library.connect` and `topbar.account`. Keep one visible button, keep `topbar.account` as its id, and change the self-test to match.
5. The main column gets a 48 pt toolbar with back and search. Move the back button (`content.back`) out of `main_panel.rs` into the toolbar with its id and its tooltip. That is the only edit you may make in `main_panel.rs`. The main panel's view then fills the space under the toolbar.
6. The search field is plain: no pill outline at rest, and a clear focus state in ink. Keep the Space key, shortcut and focus behaviour. A later task adds suggestions under it.
7. The empty part of the toolbar and of the sidebar's top drags the window.
8. Tab order follows what the eye sees: sidebar, toolbar, content, strip.

Leave the row hover code in `library.rs` alone. A shared highlight replaces it in the next round. Do not add animation. A later task does.

The account states other than signed out (connecting, reconnect, error, no playlists) also come later. They must still work and fit the new width.

Done when the VM self-test passes and you have compared the launch, connected and minimum-size screenshots with the pictures. The rows, the page header and the strip still look old in your checkout. That is expected.
