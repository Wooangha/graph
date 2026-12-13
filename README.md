# AI Graph

A desktop app (GPUI, Rust) for wiring AI agents into a directed graph. The full design is in [SPEC.md](SPEC.md).

- **Node = one agent.** Each node runs Claude CLI, Codex CLI or Antigravity CLI (`agy`, driven over ACP). It keeps its own session, resumed on every turn.
- **Workspace:** pick a project folder in the toolbar. Agents work in it by default, and each node can override it. File editing and shell commands are on by default, and you can turn them off per node to make it read-only.
- **Edge a → b:** only a can send requests to b, and b can only reply to them. Edges must form a DAG.
- **Messages are async.** An agent sends with `send_message` and ends its turn. The reply wakes the agent later as a new turn; replies that arrive together are read in one turn.
- **Notices cost no turn.** For an FYI that needs no reply, an agent uses `notify`, or `post_group` with `fyi: true`. The receiver reads it at the top of its next turn. Until then a faint **알림 N** shows above the composer. With `ttl_min`, an unread notice expires.
- **Groups:** add an **Array** (fixed size) or **Vector** (members can add members) group from the toolbar's **+ 추가** menu. Outside, a group acts as one node: its leader (★) receives every incoming request and is the only member that sends out. Inside, members talk freely and `post_group` reaches all of them.
- **Agents create agents:** turn on "에이전트 만들기" for a node and it can `spawn_node` child agents (wired to it automatically, never with more permissions than it has) and `archive_node` them when done. It can also `spawn_group` / `archive_group` whole groups and `peek_log` the agents it spawned. Caps on agent count, children, depth and total turns are in the sidebar overview.
- **MCP server:** the app runs a local MCP server with a per-node token URL. Tools: `list_peers`, `send_message`, `notify`, `reply_message`, plus `post_group` / `add_member` for group members and `spawn_node` / `archive_node` / `spawn_group` / `archive_group` / `peek_log` for agents allowed to spawn (in a group: the leader only). `list_peers` hides archived peers unless `include_archived` is set, and reports each peer's live activity (active request, inbox length, turns, idle time, last tool, open requests). Each node only sees the tools it may use.
- **Click a node** to see its live log (tools, thinking, messages) and a multiline chat box (`Enter` to send, `Shift+Enter` for newline). You can message any node.
- **Request↔reply timeline:** open the **타임라인** tab in the side panel (or pick it from the toolbar's **⋯** menu) to inspect the parent→child request tree, live durations, statuses, late replies, the tokens and cost each request used (alone and including the requests it led to), and jump straight to any agent's log.
- **Always-on backend:** agents run in a background process, so closing the window does not stop them. After a crash or reboot, unfinished work can be resumed (see below).
- **Remote control (SSH):** reach another PC's backend through an SSH tunnel and use it in this window with the full UI, or in the web console.
- **Canvas controls:** auto-layout arranges the DAG left-to-right; **화면 맞추기** (`Ctrl+0`) shows the whole graph. Zoom with `Ctrl`+wheel or `Ctrl`+`=` / `-` (25–200 %); below 60 % cards show only the name and status.
- **Safety:** each node has a turn cap and the whole graph has a total turn cap. An agent is stopped after a period with no output. The **■** button at the top right (it reads **● N 실행 중 | ■ 정지** while agents run) or Ctrl+. stops every agent. The graph-wide turn count shows up in the toolbar only once it reaches 80% of the cap.

## Notifications

When an agent stops with an error in any loaded graph of any connected machine, a toast offers **열기** (open) and **다시 시도** (retry), and the left navigator lists it under **주의 필요** until you open that agent, it works again, or you dismiss it. There is one toast per graph. An agent that is about to retry on its own is shown as **N 재시도**, not as an error, and nothing is announced for what was already there when you connect.

Under **알림** in the overview's settings tab you can choose the events: errors (on by default), answers to your own requests (off), and OS notifications while the window is in the background (off).

The same card has **새 버전이 나왔을 때** (on by default): at most once a day the app asks GitHub for the latest release and tells you once per new version. It only notifies; nothing is downloaded or installed.

## Budgets

Token and cost budgets are cumulative per graph, including across new tasks and app restarts.
At 80% usage the app shows an amber warning; at 100% it shows a red badge and starts no new turns.
Use **예산 늘리기** to open the budget settings, or **사용량 초기화** on the badge or budget card to
restart the graph's token and cost counters. The reset button is disabled until usage has been reported.
Loading a graph or reconnecting takes a quiet baseline; warnings appear once when a threshold is crossed
again after usage drops below it. Budget toast actions stay attached to their original backend and graph.

## Requirements

- Windows with the Rust GNU toolchain. `.cargo/config.toml` links with rustup's bundled lld.
- `claude`, `codex` and/or `agy` installed and logged in. `agy` is found on PATH or in `%LOCALAPPDATA%\agy\bin`.

## Run

```powershell
cargo run
```

**First run.** A PC (or remote machine) with no graph shows a setup screen instead of an example graph:

1. **작업 폴더**: pick the folder the agents work in. It is never the app's current folder; on a remote machine the folder is picked on that machine.
2. **CLI 확인**: each CLI's status, with its install and login commands to copy and **↻ 다시 점검** after installing.
3. **시작하기**: a template or a single agent, showing only the runtimes that are installed, or **빈 그래프로 시작**.

An agent with no folder (none of its own, and none on the graph) fails its turn with "작업 폴더를 선택해 주세요" instead of running somewhere unexpected.

Headless check of the CLIs, the MCP server and a reply round trip. It uses a little quota.

```powershell
cargo run -- --selftest
```

```powershell
cargo run -- --selftest reverse
```

Other modes: `agy` (Claude → Antigravity), `agy-boss` (Antigravity → Claude), `spawn` (the boss creates its helper with `spawn_node`, then archives it) and `group` (the boss asks an array group; the leader splits the work among its members).
To check that every runtime can write files in a folder:

```powershell
cargo run -- --filetest C:\temp\ws-test
```

## Backend and app (front/back split)

Agents run in a **backend** process (`ai-graph daemon`), not in the window. The desktop app is a client of it:

- Opening the app attaches to the running backend, or starts one in the background if none is running.
- **Closing the app does not stop agents.** The backend also stays up when every agent is idle, so the next window (or a remote one) connects to the same work.
- Each graph is also saved to `<workspace>/.ai-graph/<id>.json`. Opening that folder in the app (or `ai-graph <folder>`, or starting the app inside it) loads its graphs automatically.
- **Resume after a restart:** if the backend stopped while agents were working (crash, reboot, `ai-graph stop`), the running turns and queued messages are saved. After a restart they are **paused**: the canvas shows a banner with **이어서 진행** (continue) or **버리기** (discard). To continue automatically instead, turn on "재시작 후 자동으로 이어서 진행" in the overview's 백엔드 card.
- **Limit turns per CLI:** to keep many agents from running one CLI at the same time, set `max_running` in the backend's `settings.json` (or `PUT /api/settings`), e.g. `{"max_running": {"claude": 2, "codex": 1}}`. It counts every graph on that backend. Extra turns wait in their agents' queues. There is no limit by default.
- **Logs:** the backend writes timestamped messages to `daemon.log` in its store folder and keeps the previous run's as `daemon.log.1` (about 1 MB at most), so the log of a crash survives the restart. **진단 복사** on the **실행 환경 점검** card (overview settings) copies versions, CLI status, save errors and the recent log, with tokens removed, for a bug report.

```powershell
cargo run -- status    # the backend, its web console URL, and each graph's activity
```

```powershell
cargo run -- stop      # save and stop the backend (unfinished work is kept)
```

```powershell
cargo run -- daemon    # run the backend in the foreground (127.0.0.1:7878 by default; --token <t> to fix the token)
```

The backend creates no graph by itself. `daemon --workspace <dir>` starts an empty graph in `<dir>`, but only for a store that has no graph yet. Until a graph exists, `GET /api/state` answers `{"graph": null, "graphs": []}` and the web console asks for a folder to create one in.

On Linux and macOS the backend starts with the PATH of the user's login shell (`$SHELL -lic`, 5 s limit), so CLIs installed with npm, cargo or nvm are found even when it was started over SSH. If that fails, it uses `sh`'s PATH plus whichever of `~/.local/bin`, `~/.npm-global/bin`, `~/.cargo/bin` and `~/.nvm/versions/node/*/bin` exist. Windows keeps its PATH as is.

`AI_GRAPH_STORE=<dir>` points the app and backend at another data folder.

## Remote Control (SSH)

The backend only listens on `127.0.0.1`. To reach it from another machine, forward the port over SSH:

```powershell
ssh -N -L 7878:127.0.0.1:7878 user@remote-host
# Then open http://127.0.0.1:7878/?token=<token>   (ai-graph status prints the token)
```

Only the web console page takes `?token=`. Scripts that call `/api/*` must send the header `Authorization: Bearer <token>`.

In the desktop app's **원격** tab:

- **이 PC 공유** shows this backend's token, SSH command and web-console URL.
- **다른 PC 원격 접속** opens the SSH tunnel for you. **⧉ 이 창에서 열기** then shows the remote backend in this window with the full UI: canvas, logs, timeline, settings and graph list, exactly as on that PC. Use **이 PC 백엔드로 돌아가기** (overview → 백엔드) to come back.

Installing the backend on a Linux or macOS machine uses the release of the same version as the app, and goes ahead only if the file matches the SHA-256 that GitHub lists for it. It is installed as `~/.ai-graph/bin/ai-graph`. If that machine has no internet, this PC downloads the file (kept in `remote-bins/<version>/` in the store folder) and sends it over SSH.

## Shortcuts

Every shortcut comes from one table (`src/editor/shortcuts.rs`): it registers the keys, decides which keys the terminal keeps for itself, and fills the in-app sheet (? or F1). **Ctrl** below is **Cmd** on macOS.

**Undo on the canvas** records only your own edits, as changes to the nodes, edges and groups they touched. Undo reverts just those changes, so agents that other agents created in the meantime stay. Items that have disappeared since are skipped and listed in the toast. An undo or redo that would delete a running agent, or one with a session, asks first in the same bar as a delete. A restored agent starts with a fresh session and log. A delete toast's **되돌리기** works only while that delete is still the next thing to undo. Typing in the sidebar is not recorded, since text fields have their own Ctrl+Z. If the backend refuses a graph change (not a dropped connection, which is retried), that graph's undo history is cleared and a toast says so.

| Key | Action |
|---|---|
| Ctrl+S / Ctrl+Shift+S | Save / save as (JSON: graph, sessions, logs) |
| Ctrl+O | Open |
| Ctrl+N | New project |
| Delete / Backspace (canvas) | Delete the selected node or group (asks first) |
| Ctrl+Z (canvas) | Undo the last canvas edit: auto layout, move/drag, add by double-click or dropped connection, connect, edge delete, duplicate, paste, node/group delete (up to 50 per graph) |
| Ctrl+Shift+Z / Ctrl+Y (canvas) | Redo |
| Double-click (empty canvas) | Pick a runtime or preset and add an agent there (Esc or a click elsewhere cancels) |
| Drag from a right port to empty canvas | The same picker; the new agent is connected right away |
| Shift+click (canvas) | Add a node or group to the selection, or take it out |
| Ctrl+A (canvas) | Select everything on the canvas |
| ← ↑ → ↓ (canvas) | Move the selection; quick presses in a row are one undo step |
| Ctrl+D (canvas) | Duplicate the selected nodes and groups, with the edges between them |
| Ctrl+C / Ctrl+V (canvas) | Copy the selected nodes and groups as JSON, with the edges between them / paste at the pointer, into this or another graph. Copies start fresh (no session, log or spawn link), get free names and keep their own working folder; a missing folder is reported |
| Ctrl+K | Command palette: find agents, groups, graphs and commands |
| Ctrl+F | Search the activity log or timeline |
| F2 | Rename the selection (or the graph) |
| ? or F1 | Shortcut sheet |
| Ctrl+Z / Ctrl+Shift+Z / Ctrl+Y (text) | Undo / redo in text fields |
| Escape | Clear selection / cancel rename / close the palette or an open menu |
| Right-click (workspace sidebar) | Menu for a graph (rename, duplicate, delete), a folder (terminal, new graph, remove when empty) or an SSH machine |
| ↑ / ↓ | Move in the palette (in the terminal: input history) |
| Ctrl+0 | Fit graph in view (zooms out as needed) |
| Ctrl+= / Ctrl+- , Ctrl+wheel | Zoom the canvas (25–200 %). The level shows next to the fit button; click it for 100 % |
| Ctrl+B | Toggle workspace sidebar |
| Ctrl+` | Open / close the built-in terminal (내장 터미널 열기/닫기): a real PowerShell session. Drag, double-click (word) or triple-click (line) selects; Ctrl+C or right-click copies a selection; Ctrl+V or right-click pastes; Ctrl+Shift+C copies everything; Shift+PgUp/PgDn scrolls. Inside the terminal, every other shortcut goes to the shell |
| Ctrl+. | Stop all |

## Roadmap

- Direct API runtime
- In-app approval prompts for risky tool calls
- Optional git worktree per agent
