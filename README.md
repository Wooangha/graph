# AI Graph

A desktop app (GPUI, Rust) for wiring AI agents into a directed graph. The full design is in [SPEC.md](SPEC.md).

- **Node = one agent.** Each node runs Claude CLI, Codex CLI or Antigravity CLI (`agy`, driven over ACP). It keeps its own session, resumed on every turn.
- **Workspace:** pick a project folder in the toolbar. Agents work in it by default, and each node can override it. File editing and shell commands are on by default, and you can turn them off per node to make it read-only.
- **Edge a → b:** only a can send requests to b, and b can only reply to them. Edges must form a DAG.
- **Messages are async.** An agent sends with `send_message` and ends its turn. The reply wakes the agent later as a new turn.
- **Groups:** add an **Array** (fixed size) or **Vector** (members can add members) group from the toolbar. Outside, a group acts as one node: its leader (★) receives every incoming request and is the only member that sends out. Inside, members talk freely and `post_group` reaches all of them.
- **Agents create agents:** turn on "에이전트 만들기" for a node and it can `spawn_node` child agents (wired to it automatically, never with more permissions than it has) and `archive_node` them when done. It can also `spawn_group` / `archive_group` whole groups and `peek_log` the agents it spawned. Caps on agent count, children, depth and total turns are in the sidebar overview.
- **MCP server:** the app runs a local MCP server with a per-node token URL. Tools: `list_peers`, `send_message`, `reply_message`, plus `post_group` / `add_member` for group members and `spawn_node` / `archive_node` / `spawn_group` / `archive_group` / `peek_log` for agents allowed to spawn (in a group: the leader only). `list_peers` hides archived peers unless `include_archived` is set, and reports each peer's live activity (active request, inbox length, turns, idle time, last tool, open requests). Each node only sees the tools it may use.
- **Click a node** to see its live log (tools, thinking, messages) and a multiline chat box (`Enter` to send, `Shift+Enter` for newline). You can message any node.
- **Request↔reply timeline:** click **타임라인** in the toolbar (or switch tabs in the overview sidebar) to inspect the parent→child request tree, live durations, statuses, late replies, and jump straight to any agent's log.
- **Remote control (SSH):** click **원격** in the toolbar to share this PC's graph over a bearer-authenticated local HTTP API + web console, or connect to another PC's `ai-graph` through an SSH tunnel to inspect agents, view logs, and send messages.
- **Canvas controls:** auto-layout arranges the DAG left-to-right; **화면 맞추기** (`Ctrl+0`) centers the graph in view.
- **Safety:** each node has a turn cap and the whole graph has a total turn cap. An agent is stopped after a period with no output. **■ Stop all** (Ctrl+.) stops every agent.

## Requirements

- Windows with the Rust GNU toolchain. `.cargo/config.toml` links with rustup's bundled lld.
- `claude`, `codex` and/or `agy` installed and logged in. `agy` is found on PATH or in `%LOCALAPPDATA%\agy\bin`.

## Run

```powershell
cargo run
```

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

## Remote Control (SSH)

Run `ai-graph` headlessly as a remote server (binds to `127.0.0.1:7878` by default and prints the generated bearer token and SSH command):

```powershell
cargo run -- --serve
# Optional custom bind address and fixed token:
cargo run -- --serve 127.0.0.1:7878 --token <your-token>
```

You can also start/stop the host server from the desktop app under the toolbar **원격** button (or the **원격** tab in the overview sidebar).

From another machine, connect via SSH port forwarding and open the web console in a browser:

```powershell
ssh -N -L 7878:127.0.0.1:7878 user@remote-host
# Then open http://127.0.0.1:7878/?token=<token>
```

Or use the **다른 PC 원격 접속 (SSH 클라이언트)** section inside the desktop app's **원격** tab to open the SSH tunnel automatically, inspect remote agents/logs, send messages, or launch the remote web console.

## Shortcuts

| Key | Action |
|---|---|
| Ctrl+S / Ctrl+Shift+S | Save / save as (JSON: graph, sessions, logs) |
| Ctrl+O | Open |
| Ctrl+N | New project |
| Delete | Delete the selected node |
| Escape | Clear selection / cancel drag |
| Ctrl+0 | Fit graph in view |
| Ctrl+B | Toggle workspace sidebar |
| Ctrl+` | Open / close the built-in terminal (내장 터미널 열기/닫기) |
| Ctrl+. | Stop all |

## Roadmap

- Direct API runtime
- In-app approval prompts for risky tool calls
- Optional git worktree per agent
