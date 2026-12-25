# Task 6-room-queue

Your part is the listening view (the "room") and the queue column. Today both live in one "Now playing" panel. They become two separate things.

First run `git switch -c redesign/06-room feat/redesign`. Then read `redesign/BRIEF.md` in full and follow it. Then read "The idea", "Tokens", "Motion" and "Phase 6" in `redesign/PLAN.md`, and pictures 1, 4, 6 and 7 in `redesign/shots/` ("Listening view", "Queue open", "Paused", "Smallest window with queue", queue rows). `redesign/components.html` has exact sizes and CSS.

You own: `src/macos/ui/now_playing.rs`, which you split into `ui/room.rs` and `ui/queue_column.rs`, the player state in `src/app.rs`, the layout and menus in `src/macos/ui.rs`, the cover and the queue button in `src/macos/ui/player_bar.rs`, and the matching steps in `src/macos/selftest.rs`. Another agent is adding the cover colour in `theme.rs`, `art.rs`, `accent.rs` and the colour call sites. Others are finishing page states, dialogs and suggestions. Keep your edits in shared files small.

State:
1. `player.column_visible` becomes `queue_open`, and `room_open` is new. Delete `ensure_player_column_visible` and every call to it. Playing a song opens nothing. That rule served a video embed that is gone. Update the tests.
2. Playback continues exactly as before whether either is open.

Queue column:
3. A 296 pt column on the right on the canvas, behind a hairline, fixed width. It opens from `bar.playerToggle` in the strip and with ⌥⌘U. In a small window the sidebar becomes the rail first, as `compute_split_widths` does today.
4. 46 pt rows as in picture 7: playing, up next, pointer over with a remove button, picked up. Use `RowHighlight` from `ui/highlight.rs` and delete this table's per-row `hovered` cells and `set_hovered`.
5. Drag to reorder calls the existing `Queue::move_entry(id, to_index)` through a new message. While dragging, the other rows make room, and Esc cancels. Keyboard: ⌥↑ and ⌥↓ move the selected row, ⌫ removes it, Return plays it. VoiceOver gets "Move up" and "Move down" actions and hears the new position.
6. Keep the row context menu and Clear. An empty queue is one line of text.

Room:
7. Clicking the strip cover (new id `bar.artwork`), or ⌥⌘P, opens a full view over the sidebar and the main column. The strip stays. It is filled with the room colour, which is the canvas until the colour agent's work lands. Read it from one function.
8. It shows the big cover, title at 40 pt, artist, album and audio quality, an add button, and what plays next, as in picture 1. Artist and album are links that close the room and open the page.
9. Esc, the X, the big cover, or ⌥⌘P closes it, and focus returns to where it was. What is under it cannot be clicked, focused or read by VoiceOver while it is open.
10. It keeps the ids `player.pane`, `player.artwork`, `player.title`, `player.subtitle`, `player.quality` and `player.close`. The queue can be open beside it.
11. If the queue empties or playback stops, the room closes.
12. At 860x640 nothing is cut off, with and without the queue. The cover stays a square of at least 160.

Load the big cover at a size that fits, and only while the room is open. Open and close at once, with no animation. A later task flies the cover between the strip and the room, so give both cover views a stable frame it can read.

Self-test: after a double-click nothing opens. Click `bar.artwork` and wait for `player.pane`. Reorder with the keyboard and check what plays next. Add one screenshot each of the room, the room with the queue, the queue alone, and the smallest window with the queue.

Done when the self-test passes apart from the playback failure the brief describes, and you have compared all four with the pictures.
