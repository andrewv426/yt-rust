# Rules for every redesign task

Goal: rebuild the yt-rust interface so it is minimal, with taste in how it moves and behaves. The design is settled. Build it. Do not redesign it.

## Start

1. You are in your own checkout, but it starts on an old commit. Run `git switch -c <your branch> feat/redesign` first. Your task names the branch.
2. Read `AGENTS.md`, `redesign/PLAN.md` and the pictures in `redesign/shots/`. `redesign/components.html` has the exact CSS and text behind the pictures.
3. Give your checkout its own build folder, once. It is a copy-on-write clone, so it takes a second and almost no disk:
   ```
   test -d target || cp -cpR /Users/andrewvong/Documents/Projects/yt-rust-redesign/.build/cargo-seed target
   ```
   Then run `export PATH="$HOME/.cargo/bin:$HOME/.local/bin:$PATH"; unset CARGO_TARGET_DIR` in every shell. Never point two checkouts at one build folder. They write the same test program, so you can run another agent's tests and see a false pass. The disk is nearly full, so keep to this one folder and skip release builds unless your task asks for one.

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
- The guest can reach YouTube most of the time, but not always. Only "playback, queue, transport, and visibility" may use the network. If only that step fails, and the app log says "error sending request" or "Sign in to confirm you're not a bot", run it once more and report both results. Any other failure is yours to explain. New steps must use the fixtures and must pass without a network.
- A step must not depend on what an earlier step left open or selected. Set the state you need at the start.
- Do not `cd` into another checkout. Only your own.
- Never launch the app, open a window, take a screenshot or send input on the host Mac. Everything visible happens in the VM.

## Finish

- Commit on your branch in small, plain commits (`feat(ui): ...`). No `Co-Authored-By` line and no mention of an AI tool. Your tool may add such a line by itself. Run `git log --format=%B feat/redesign..` before you finish, and amend any commit that has one.
- Do not push, open a PR, or merge. The lead merges.
- Report: branch and head commit, what changed, the exact result of each check, screenshot paths, and anything you left out or are unsure about. Do not claim a check you did not run.
