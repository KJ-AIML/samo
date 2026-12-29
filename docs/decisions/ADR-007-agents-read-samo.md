# ADR-007: Agents may read Samo

**Date:** 2026-12-29
**Status:** Asked for by KJ on 2026-12-29. The choices marked [call] are open until KJ approves the pull request.
**Product:** Samo (`samo`)
**Builds on:** ADR-001 (R2 the Trash, R3 honest readings, R31 what may be suggested) and ADR-006 (Windows).

---

## 1. Intent

**[KJ]** An agent such as Claude Code should know what can be cleared, and how the computer is doing, without
scanning the disk itself.

An agent asked to free space runs `du` and `find` over a home folder. That takes minutes and most of its attention,
and then it guesses from names what is safe. Samo has already measured the folder, and its rules (R31) already say
which folders can be made again.

## 2. Goals and anti-goals

**Goals**
1. An agent gets Samo's suggestions, disk use, system state and busiest apps, at once.
2. It works with today's agents and with the Model Context Protocol's newest version.
3. The person decides whether agents get in, in one place.

**Anti-goals**
1. An agent never deletes, moves or stops anything through Samo.
2. Nothing listens on the network, and Samo sends nothing anywhere.
3. No old suggestion is told as if it were still true.

## 3. Design

- **The agent starts Samo's own program**, as `samo-gpui mcp`. It answers over its input and output, opens no window,
  and ends when the agent closes the connection. **[call]** Not a local web server: any website or program can knock on
  a port, and Samo would have to run.
- **They share a folder, `Agents`**, in Samo's Application Support (`%LOCALAPPDATA%\Samo` on Windows), which only the
  user can open. It holds whether access is on, and the last scan of each of the 5 newest measured folders. The app
  writes a scan there when one finishes, only while access is on. So an agent gets answers when Samo is closed too,
  with the time they were measured.
- **Five tools**, all reading:

| Tool | Answers |
| --- | --- |
| `what_to_clear` | The folders Samo suggests, each checked on the disk again first, and how to clear them |
| `disk_usage` | Free space now, and the kinds, folders, files and projects that take the most, from the last scan |
| `system_status` | CPU, memory and pressure, swap, disk, network, uptime, and heat on a Mac |
| `top_processes` | The apps using the most CPU, memory or disk |
| `measure_again` | Scans a folder Samo has already measured |

- **[call]** `measure_again` takes only folders the person has measured in Samo, so what an agent can have scanned is
  chosen in Samo.
- **[call]** No tool moves a folder to the Trash. One that asks in Samo's window first could come later, as its own
  decision.
- **Two forms of the protocol.** 2026-07-28 has no handshake: each request names its version, and `server/discover`
  says what the server is. Earlier versions, back to 2024-11-05, begin with `initialize`. Samo answers both, in about
  150 lines over `serde_json`, which the workspace already had.
- **Settings → Agents** has the switch, and once on, a button that copies the command for Claude Code and one that
  copies JSON for other agents.
- **On Windows the agent starts a copy**, `Agents\samo-agent.exe`. Windows won't replace a program that runs, so an
  open agent would otherwise stop Samo from updating. Samo brings the copy up to its own version when it opens.

## 4. Rule

| Rule | Protects | How | Proof |
| --- | --- | --- | --- |
| **R33 — Agents read, and only when let in** (0.7.0) | Anti-goals 1–3 | Access is off until it is turned on in Settings, and is asked for at every call, so turning it off holds at once for agents already connected; it also deletes the scans kept for them. No tool deletes, moves, stops or changes anything outside the `Agents` folder. A suggestion is told only if, now, the folder is the one measured (R2's identity) and R31 still allows it. It speaks over pipes, never a socket. | `agents::*::tests`, `artifacts::tests::a_suggestion_holds_only_while_what_made_it_safe_does`, `tests/agents_mcp.rs` |

## 5. What it doesn't cover

- **An agent has its own hands.** One that may run commands can delete files without Samo. The answer tells it to ask
  first and to use the Trash; Samo can't make it.
- **What an agent reads goes where the agent goes**: names of files, projects and apps reach its provider. Settings
  says that agents see them.
- **Sizes are the scan's.** Whether a folder is still there and still safe is checked again; how big it has become is not.
- **A repository deep inside a `dist` or `build`** put there after the scan is seen only at the next one.
