# Task 9-light

The app follows the system's light and dark appearance, and it costs nothing when idle.

First run `git switch -c redesign/09-light feat/redesign`. Then read `redesign/BRIEF.md` in full and follow it. Then read "Tokens" and phase 8 in `redesign/PLAN.md`, picture 5 in `redesign/shots/`, and the light values in `redesign/components.html`.

You own every file under `src/macos/`. No other agent is working while you do.

Do this:
1. Stop forcing dark in `ui.rs`. The window follows the system. The switch happens live, with the window open.
2. Find everything that keeps a resolved colour: `CALayer` colours, `CGColor`, cached images made with `symbol_with_color`, attributed strings, shadows and tinted placeholders. Each redraws when the appearance changes. `motion::resolved_color` resolves a colour for the view that owns a layer. Layers must not call `.CGColor()` on a token directly.
3. Compare every page, menu, dialog, the picker, suggestions, the strip, the queue and the room with picture 5. Fix contrast below 4.5 to 1 for text and 3 to 1 for controls. Scrims over covers stay dark in both.
4. Menus and the menu bar follow by themselves. Check that the picker's popover does.
5. Increase Contrast works in light too.
6. The self-test gets a setting, `YTRUST_SELFTEST_APPEARANCE=light|dark`, which sets the app's appearance at the start. `Scripts/vm-selftest.sh` passes it through and defaults to dark. The launch check compares with the chosen one. One step switches the appearance with the window open, and checks one layer colour before and after.
7. Measure idle CPU in the guest for this branch and for `origin/main`: signed out on Home with nothing playing, then paused, then playing with the window hidden, 30 seconds each, three times. Give all the numbers and the command. If this branch is higher, find out why.

Run the self-test once in each appearance.

Tests: each token resolves to its light and dark value (some exist), and a changed appearance marks a cached colour stale.
