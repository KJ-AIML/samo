# Devlog 0022 — Samo 0.6.4: suggestions that are safe to take, and a console only its own page can use

- **Date:** 2026-12-29
- **From:** a review of 0.6.3 (`ac59470`). Each fault below was reproduced before it was fixed.

## What was wrong
- **Samo suggested clearing code.** A folder was "build output" by its name alone, so `src/build` in a repository was one. On one developer's Mac, 89 paths named that way held files kept in git. A *file* named `dist` counted too.
- **Any website could use the web console.** `samo-server` allowed every origin and asked for nothing. With `Origin: https://evil.example` it scanned, moved a folder to the Trash and ended a process.
- **"Make room" could shrink Windows' Recycle Bin.** With the bin off and a limit of 21,029 MB, a 100 MB item set the limit to 164 MB, and Windows pushes out what no longer fits. The same happened with no limit set.

## Changes
- **R31 (`samo-domain::artifacts`, `git_index`).**
  - A folder holding files git keeps is never suggested, and a repository whose index can't be read gets no suggestions.
  - Samo reads the index itself (versions 2 to 4, SHA-1 and SHA-256, worktrees and submodules). It doesn't run `git`, which on a Mac without developer tools opens an install dialog.
  - `target` and `venv` need a sign of the tool that wrote them.
  - `dist` and `build` need a project beside them whose tools write them, a repository that ignores them, and no repository inside.
- **R32 (`samo-server::guard`).** The console answers only its own page, by address or `localhost`, and can't be shown in a frame. The CORS layer is gone. The dev page still works through Vite's proxy, which now keeps the browser's host.
- **R27 (`samo-windows::cleanup`).** The new limit is never less than the one now. With none set, that is Windows' own: 10% of the volume's first 40 GB and 5% of the rest.

## Not covered
- Ignore patterns cleverer than a folder's name or path (`dist-*`), a global ignore file, and a project outside git: `dist` and `build` there are measured but not suggested.
- Another program on the same computer can still call the console.
- The Recycle Bin plan still says an item "fits" when it is under the limit, without counting what the bin already holds.

## Checked
- `cargo fmt`, `cargo clippy --workspace --all-targets -- -D warnings`, the static gates, and `cargo test --workspace` on macOS: 561 passed, 0 failed, 2 ignored. `samo-windows` was linted for Windows from the Mac; its tests run in CI.
- Each rule of R31 was removed in turn in a copy: a test failed every time.
- **A real folder** (about 950,000 files, 109 repositories): 371 suggestions before, 265 after. Git was asked about each of the 265, and none holds a file it keeps. The scan takes as long as before (26 s).
- **The real server**, asked from another origin and under another host name: 403 for the Trash, ending a process, the preflight and reading; the folder and the process were still there. Its own page, `curl` and the Vite dev page work.
