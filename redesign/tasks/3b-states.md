# Task 3b-states

Your part is every page state that is not a list of songs, and the account states in the sidebar.

First run `git switch -c redesign/03b-states feat/redesign`. Then read `redesign/BRIEF.md` in full and follow it. Then read "The idea", "Tokens", "Motion" and "Phase 3b" in `redesign/PLAN.md`, and pictures 3, 4 and 8 in `redesign/shots/`. `redesign/components.html` has exact sizes, CSS and text.

You own: the state card, banner, continuation footer and table highlight wiring in `src/macos/ui/main_panel.rs`, all of `src/macos/ui/library.rs`, the toolbar page title in `src/macos/ui/topbar.rs` with its wiring in `src/macos/ui.rs`, and new steps in `src/macos/selftest.rs`. Other agents are changing `player_bar.rs`, `now_playing.rs`, `sheets.rs`, the message strings in `app.rs` and `workers.rs`, the toast code in `main_panel.rs`, and the search field and its new suggestion list in `topbar.rs`. Leave those alone and keep your edits in shared files small.

Do this:
1. Loading shows still grey shapes where the header and rows will be. It appears only after 250 ms, so a fast page never flashes. It replaces the spinner card. No shimmer and no timer that redraws.
2. Offline, not found, private, empty search and empty playlist are a short line, one sentence and at most one button, aligned left with the content. No large symbols and no card.
3. The banner is one line between hairlines under the toolbar, with a small icon, at most one action, and a close button. Long text shortens and shows in full in a tooltip.
4. The "loading more" and "could not load more" footer is one quiet line in the list.
5. The six account states in the sidebar share one layout: a line of text and one button. Check each one at 208 and at the 76 pt rail. In the rail an account problem needs a visible mark and a tooltip that says what is wrong.
6. When the page header has scrolled away, the toolbar shows the page title and a small play button to the right of the search field. They fade in and out over 120 ms, and appear at once with Reduce Motion. They give way before the search field gets too narrow. Ids: `toolbar.title` and `toolbar.play`.
7. The library table uses `RowHighlight` from `ui/highlight.rs` like the track table does. Delete its per-row `hovered` cells and `set_hovered`. The selected playlist has the selection fill.
8. All text here follows the unslop skill at `/Users/andrewvong/.claude/plugins/cache/open-pstack/pstack/1.21.0/skills/unslop/SKILL.md`. Read it in full first. Say what happened, then what to do. Straight quotes, whole sentences, sentence case, no em dashes. Report a before and after table.
9. Each state must work without a mouse and with VoiceOver. A state that replaces the page is announced once.

Take a self-test screenshot of: loading, offline, not found, an empty playlist, the banner, a header scrolled away, and the reconnect state in the sidebar and in the rail. Use the fixtures. Do not depend on the real network. The loading picture needs a fixture that stays pending.

Done when the self-test passes apart from the playback failure the brief describes, and you have compared every one of those screenshots with pictures 3, 4 and 8.
