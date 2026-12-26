# Task 9-light

The app follows the system's light and dark appearance.

First run `git switch -c redesign/09-light feat/redesign`. Then read `redesign/BRIEF.md` in full and follow it. Then read "Tokens" and phase 8 in `redesign/PLAN.md`, picture 5 in `redesign/shots/`, and the light values in `redesign/components.html`.

You own every file under `src/macos/`. No other agent is working while you do.

Do this:
1. Stop forcing dark in `ui.rs`. The window follows the system. The switch happens live, with the window open.
2. Find everything that keeps a resolved colour: `CALayer` colours, `CGColor`, cached images made with `symbol_with_color`, attributed strings, shadows and tinted placeholders. Each redraws when the appearance changes. `motion::resolved_color` resolves a colour for the view that owns a layer. Layers must not call `.CGColor()` on a token directly.
3. Compare every page, menu, dialog, the picker, suggestions, the strip, the queue and the room with picture 5. Fix contrast below 4.5 to 1 for text and 3 to 1 for controls. Scrims over covers stay dark in both.
4. Menus and the menu bar follow by themselves. Check that the picker's popover does.
5. Increase Contrast works in light too.
6. The self-test gets a setting, `YTRUST_SELFTEST_APPEARANCE=light|dark`, which sets the app's appearance at the start. `Scripts/vm-selftest.sh` passes it through and defaults to dark. The launch check compares with the chosen one. One step switches the appearance with the window open, and checks one layer colour before and after.

Already merged since the pictures were made, so check these in light too: the cover flight (`flight.rs`), the cover slides, the sidebar and queue springs, the page fades, the suggestion list's closing picture (`suggestions.rs`), and queue dragging. A flight or a closing picture that is under way when the appearance changes may finish in the old colours. Nothing may keep them after it ends.

Leave idle CPU to the lead. It is being measured separately.

`appkit::click_control` now fails when another view covers the control's centre. If it fails for you, a real click would miss too, so fix the view and not the test.

Number new pictures from 60.

Run the self-test once in each appearance.

Tests: each token resolves to its light and dark value (some exist), and a changed appearance marks a cached colour stale.
