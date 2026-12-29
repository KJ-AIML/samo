# Devlog 0023 — Samo 0.7.0: agents may read Samo

- **Date:** 2026-12-29
- **From:** KJ: an agent should know what to clear, and how the computer is doing, without scanning.

## Changes
- **`samo-gpui mcp`** answers an agent over the Model Context Protocol, with no window and no socket (ADR-007, R33).
  Five tools, all reading: `what_to_clear`, `disk_usage`, `system_status`, `top_processes`, `measure_again`.
- **Settings → Agents** turns it on, and copies the command for Claude Code or JSON for others. It is off until then.
- **`samo-domain::still_suggested`** checks a scan's suggestions against the disk as it is now. The scan and it share
  one rule for git (`git_allows`).
- **Windows:** agents start a copy of Samo, so an open one doesn't keep Samo from updating.

## Learned
- On a Mac, a temporary folder's real path is under `/private`, which R2 protects, so Samo suggests nothing there.
  Tests that need a suggestion use the path as given.
- `a_second_launch_asks_the_first_to_show` failed once here and couldn't be made to fail again. A program started by
  another test can hold the lock for a moment after it is dropped, so the test now waits up to 2 s for it.

## Checked
- `cargo fmt`, `cargo clippy --workspace --all-targets -- -D warnings`, the static gates, and `cargo test --workspace`
  on macOS: 579 passed, 0 failed, 2 ignored. The app and `samo-windows` were linted for Windows from the Mac; their
  tests run in CI, with `samo-gpui mcp` started over real pipes there too.
- Nine rules were taken out in turn in a copy (the switch, the second look at the disk, git, the newer scan, the
  handshake's two forms): a test failed every time.
- **A real folder** (988,172 files): measuring it takes 26 s; `what_to_clear` then answers in 0.01 s, or about 1 s the
  first time, with 265 folders of 15.7 GB, each looked at again.
- **The official Python client** (`mcp` 2.4.1) agreed on 2026-07-28 with its newer client and on 2025-11-25 with its
  older one, and called the tools.
- **The switch**, clicked in a real window: off deleted the scans kept, on kept the last one again. The two copy
  buttons weren't clicked, so as not to replace what was on the clipboard.
