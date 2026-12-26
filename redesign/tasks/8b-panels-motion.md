# Task 8b-panels-motion

The sidebar, the queue, pages and the suggestion list move the way the plan says, and dragging in a long queue works.

First run `git switch -c redesign/08b-panels-motion feat/redesign`. Then read `redesign/BRIEF.md` in full and follow it. Then read "Motion" in `redesign/PLAN.md`, `src/macos/ui/motion.rs`, and in `redesign/components.html` the CSS for `.win`, `.pop`, `.sug` and the page change.

You own: the layout code in `src/macos/ui.rs` (`apply_layout`, `compute_split_widths`, the split view callbacks), `src/macos/ui/queue_column.rs`, `src/macos/ui/main_panel.rs`, `src/macos/ui/home.rs`, `src/macos/ui/suggestions.rs`, and `src/macos/ui/library.rs`. Another agent owns `room.rs`, `player_bar.rs`, a new `flight.rs` and the part of `Ui::render` that handles `room_open_changed`. It also adds helpers at the end of `motion.rs`. If you need helpers there, put them directly above `set_shape_path`.

Do this:
1. **Sidebar and queue widths.** Collapsing the sidebar and opening or closing the queue move with the 0.42 s spring. This is the one place where numbers are tweened instead of layers: keep the current widths in the layout state and move them to the target that `compute_split_widths` gives. Drive the steps with `NSView`'s display link, and stop it when the widths settle. It must never run otherwise. Work out the spring with a small pure function of time, with tests for the start, the end and turning round in the middle with its speed kept.
   - Toggling again in mid-move turns round from the current width.
   - Resizing the window or dragging the divider moves at once and ends the spring.
   - Queue content keeps its full width and is uncovered by the moving edge. It does not squeeze.
   - The rail switch (`set_rail_mode`) happens once, at the moment that looks right, not on every step.
   - Launch, full screen and Reduce Motion set the widths at once.
   - Loading a frame must stay cheap. If a step takes over 8 ms with a 500-song playlist open, say so with the number.
2. **Pages.** Moving to another page fades and rises 6 pt over 220 ms with `content_timing`. Loading more rows, an edit, or a render of the same page does not. With Reduce Motion it is a 120 ms fade.
3. **Suggestions.** The list opens in 120 ms with a fade and 4 pt of travel from the field, and closes in 80 ms. Typing changes its height with no animation. Its highlight already glides.
4. **Queue drag.** Dragging near the top or bottom edge scrolls the list, faster the closer to the edge. The dragged row stays under the pointer.
5. **Queue changes under a drag.** If the song changes or the queue changes while a row is dragged, the drag carries on if its row still exists, and the drop lands where the pointer shows. If the row is gone, the drag ends quietly. Today a reload drops the lifted look.
6. **Dropped, added and removed rows.** After a drop the row settles into place with the 0.22 s spring. A row that leaves or joins fades over 120 ms while the others close the gap. Use `NSTableView`'s own row insert, remove and move calls if they keep selection and focus right. A whole new queue just appears.

Rules that matter here:
- `layout_all` runs on every render. A render in mid-move must not restart or end the move.
- `layout_all` must stay the only place that sets the split frames.
- Keep `check_resize_and_accessibility` green. It reads widths after a wait, so check what it waits for.

Tests: the spring function, the scroll speed function, and the drag rules in 5 as a pure function over entry ids.

Self-test: add one step after "listening room, queue column, and keyboard reorder". Toggle the queue and read the width 100 ms later (between the ends) and one second later (at the end). Toggle twice quickly and check it ends in the right state. Check that no display link runs at rest. Drag a row to the bottom edge of a 40-song queue with synthetic events and check it scrolled. Take a picture in mid-move. Number pictures from 50.

Report what you could not judge from still pictures.
