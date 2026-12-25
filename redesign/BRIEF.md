# Rules for every redesign task

Goal: rebuild the yt-rust interface so it is minimal, with taste in how it moves and behaves. The design is settled. Build it. Do not redesign it.

## Start

1. You are in your own checkout, but it starts on an old commit. Run `git switch -c <your branch> feat/redesign` first. Your task names the branch.
2. Read `AGENTS.md`, `redesign/PLAN.md` and the pictures in `redesign/shots/`. `redesign/components.html` has the exact CSS and text behind the pictures.
3. Run these in every shell:
   ```
   export PATH="$HOME/.cargo/bin:$HOME/.local/bin:$PATH"
   export CARGO_TARGET_DIR=/Users/andrewvong/Documents/Projects/yt-rust-redesign/target
   ```
   The disk is nearly full. Do not create another build folder. Cargo may wait for another agent's build to finish. That is normal.

## Work

- Edit only the files your task lists. Another agent owns every other file right now. If you must touch one, keep it to a line or two and say so in your report.
- Match the code around you. Keep the change small and direct. Comments are short, casual, and only explain a reason the code cannot show.
- Keep every accessibility identifier unless your task says to change it. The self-test finds views by id.
- No new crates unless your task names one.
- Keep the performance work from PRs 16 to 19. No timers that redraw, no copying `App`, no full-size images in list rows. Let Core Animation run anything that repeats.
- `Ui::render` calls `layout_all`, which resets every view frame. Never animate a view frame. Animate layers.

## Check

- `cargo test --locked` passes. `cargo clippy --locked --all-targets` adds no warnings in lines you wrote.
- If you changed anything visible, run `Scripts/vm-selftest.sh`. It runs in a headless VM. Open the screenshots it writes under `.build/vm-selftest/` and compare them with `redesign/shots/`.
- The VM is shared. "Another test runner is using flotion-test" (exit 2) means wait a minute and run it again. Never stop someone else's run.
- Live playback and the catalog checks use the real network. If one fails, read `app.log` in the results folder. "error sending request" means the guest network failed, so run it again. Any other failure is yours to explain.
- Do not `cd` into another checkout. Only your own.
- Never launch the app, open a window, take a screenshot or send input on the host Mac. Everything visible happens in the VM.

## Finish

- Commit on your branch in small, plain commits (`feat(ui): ...`). No `Co-Authored-By` line and no mention of an AI tool.
- Do not push, open a PR, or merge. The lead merges.
- Report: branch and head commit, what changed, the exact result of each check, screenshot paths, and anything you left out or are unsure about. Do not claim a check you did not run.
