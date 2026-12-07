# Testing

Use the `andrew-vm-testing` skill for macOS app and browser-flow checks. Start with `Scripts/vm-selftest.sh`. Its foreground UI runs on the headless Tart guest. For a release DMG use `Scripts/vm-selftest.sh --verify-image`; for the browser handoff use `Scripts/vm-selftest.sh --oauth-smoke`.

Keep test input, app launches, browser navigation, focus and screenshots inside the guest. This applies to subagents too. Testing on Andrew’s desktop requires his explicit permission for that action. If Tart is unavailable, report the failing prerequisite and the check that remains.
