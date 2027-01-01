<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/logo-ideas/wovi/logo-dark.svg">
  <source media="(prefers-color-scheme: light)" srcset="docs/logo-ideas/wovi/logo-light.svg">
  <img alt="Wovi" src="docs/logo-ideas/wovi/logo-light.svg" width="320">
</picture>

# Wovi

이전 이름: AI Graph

A desktop app (GPUI, Rust) for wiring AI agents into a directed graph. Each node runs Claude CLI, Codex CLI or Antigravity CLI, and agents send each other requests along the edges. The app's UI is in Korean; the [glossary](#glossary-korean-ui-labels) translates its labels.

[Quickstart](#quickstart) · [Concepts](#concepts) · [Troubleshooting](#troubleshooting) · [Reference](#reference) · [Glossary](#glossary-korean-ui-labels) · [Getting started, step by step](docs/getting-started.md) · [Design spec](SPEC.md)

## Quickstart

**1. Get the app (Windows).** Download [ai-graph-desktop-windows-x86_64.zip](https://github.com/Wooangha/graph/releases/latest/download/ai-graph-desktop-windows-x86_64.zip), extract it and run `ai-graph.exe`. The download is not signed, so Windows may ask you to confirm the first start. To build it yourself, see [Build from source](#build-from-source).

<details>
<summary><b>macOS (experimental)</b></summary>

The Mac app is new and has only been tried on build servers. It needs macOS 11 or later.

1. Download the zip for your Mac: [Apple silicon](https://github.com/Wooangha/graph/releases/latest/download/ai-graph-desktop-macos-arm64.zip) or [Intel](https://github.com/Wooangha/graph/releases/latest/download/ai-graph-desktop-macos-x86_64.zip). Extract it and move **Wovi** to the Applications folder (named **AI Graph**, or `AI Graph.app`, through version 0.2.1).
2. Open it once. macOS blocks it, because the app is not notarized by Apple. Close the message without moving the app to the Trash.
3. Within an hour, open **System Settings → Privacy & Security**, scroll down to **Security**, click **Open Anyway** and confirm with your password. On macOS 14 and earlier you can also right-click the app and choose **Open**.

macOS asks for this again after each new download.

If you replace the app in Applications with a newly unzipped one, macOS may run it from a read-only temporary copy (the 앱 업데이트 card then says 격리 실행). Press **격리 풀고 다시 열기** on the card, or run `xattr -dr com.apple.quarantine /Applications/Wovi.app` in Terminal and open the app again.

</details>

**2. Follow the first-run screen.** It asks for a work folder (**작업 폴더**), shows which CLIs were found (**CLI 확인**) and lets you start (**시작하기**) from a template, a single agent or an empty graph.

**3. Install and log in to at least one CLI.** Agents run through these, with your own account. In **CLI 확인**, press **설치** (install) and then **로그인** (log in) on a CLI's row; the login opens in the app's terminal. To do it yourself, use the vendor's own installer:

| CLI | Windows (PowerShell) | Linux, macOS | Log in |
|---|---|---|---|
| Claude | `irm https://claude.ai/install.ps1 \| iex` | `curl -fsSL https://claude.ai/install.sh \| bash` | `claude auth login` |
| Codex | `irm https://chatgpt.com/codex/install.ps1 \| iex` | `curl -fsSL https://chatgpt.com/codex/install.sh \| sh` | `codex login` |
| Antigravity (`agy`) | `irm https://antigravity.google/cli/install.ps1 \| iex` | `curl -fsSL https://antigravity.google/cli/install.sh \| bash` | `agy login` |

**4. Talk to an agent.** Click a node, type in the box at the bottom right and press `Enter`. Its work shows up live above the box.

[docs/getting-started.md](docs/getting-started.md) goes through this in detail and then builds a two-agent graph by hand.

## Concepts

```mermaid
flowchart LR
    you(["You"]) -. "message any node" .-> lead
    lead["lead (Claude)"] -- "request" --> coder["coder (Codex)"]
    coder -. "reply" .-> lead
    lead -- "request" --> team
    team -. "reply" .-> lead
    subgraph team["review team (group)"]
        leader["★ leader"] <--> m1["member"]
        leader <--> m2["member"]
    end
```

- **Node = one agent.** Each node runs one CLI (`agy` is driven over ACP) and keeps its own session, resumed on every turn.
- **Edge a → b:** only a can send requests to b, and b can only reply to them. Edges must form a DAG.
- **Messages are async.** An agent sends with `send_message` and ends its turn. The reply wakes the agent later as a new turn; replies that arrive together are read in one turn.
- **Groups** act as one node from outside: the leader (★) receives every incoming request and is the only member that sends out. Inside, members talk freely.
- **Work folder:** agents work in the graph's folder unless a node has its own. File editing and shell commands are on by default, and you can turn them off per node to make it read-only.
- **The backend does the work.** Agents run in a background process, so closing the window does not stop them.

## Troubleshooting

Start with **개요 → 설정 → 실행 환경 점검** (overview → settings → environment check): it shows each CLI's version and login state, and can install, update and log in to it (see [CLIs](#installing-and-updating-clis)). **진단 복사** copies everything a bug report needs, with tokens removed.

| Problem | What to do |
|---|---|
| **A CLI shows 미설치 or 사용할 수 없음** | Press **설치** on its row, or install it yourself and press **↻ 다시 점검**. If it is installed, make sure that its folder is on `PATH`; the folders that the vendors' installers use are found without that. The backend keeps the `PATH` it started with, so after changing `PATH`, stop it with **백엔드 종료** (or `ai-graph stop`) and open the app again. On Linux and macOS the login shell's `PATH` is used. |
| **An agent stops with a login error** | Press **로그인하기** on the message, then **로그인** on the CLI's row, and after logging in **다시 시도** on the error. For a remote machine this logs in on that machine. If you use a terminal of your own, log in as the same user the backend runs as. |
| **Usage limit reached (quota)** | The card shows **⏳ … 복구**: the agent waits and goes on by itself when the limit resets. When the reset is more than an hour away it shows the limit instead, e.g. **⏳ Codex 주간 한도 · 12월 20일 02:24**. Agents on the same account, in every graph of that backend, wait with it instead of each failing in turn; when the time comes one tries first and the rest follow. **지금 재시도** or a message to the agent tries now. **개요 → 사용량 → 계정 한도** shows what is left per CLI, on the machine you are looking at. To go on now, change the agent to another CLI or model in its **설정** tab. If the app's own budget ran out instead (**예산 소진**), see [Budgets](#budgets). |
| **Port 7878 is in use** | Nothing to do on this PC: the backend takes another free port and the app finds it. `ai-graph status` prints the port in use. If you forward the port yourself with `ssh -L`, use that one as the remote port; the app's own SSH connection already does. |
| **"작업 폴더를 선택해 주세요"** | Neither the agent nor its graph has a work folder. Click **폴더 선택** in the toolbar. |
| **Nothing runs after a restart** | Unfinished work is paused on purpose. Choose **이어서 진행** (continue) or **버리기** (discard) on the canvas. |
| **The backend doesn't start** | Read `daemon.log` and `daemon.log.1` in the store folder: `%APPDATA%\ai-graph` on Windows, `~/.ai-graph` on Linux and macOS. |

With the downloaded app, run the commands in its folder as `.\ai-graph.exe status`. From source, use `cargo run -- status`.

## Reference

### Features

- **Models:** Claude includes Fable, Opus, Sonnet and Haiku, shown with the version they last ran as on that machine (**Opus 5.6**). The names follow new versions; pick **고정** to stay on one. Codex's model list and descriptions come from the installed CLI, with its cache and a built-in list as fallbacks; installing, updating or signing in refreshes the list. Remote graphs use that machine's model lists; older backends fall back to this PC's lists. The empty Codex model still uses `gpt-6.1-sol`.
- **Notices cost no turn.** For an FYI that needs no reply, an agent uses `notify`, or `post_group` with `fyi: true`. The receiver reads it at the top of its next turn. Until then a faint **알림 N** shows above the composer. With `ttl_min`, an unread notice expires.
- **Waiting messages stay at the bottom.** A message an agent has not started on yet stays at the end of its log, marked **대기 중**, with **수정** (edit) and **취소** (cancel). When its turn starts, it moves to that point of the log, and the work follows right below it. Requests and replies from other agents that wait are summed up in one line above. **대기 N ↓** above the composer always shows how many wait; click it to go there.
- **Add to running work.** While an agent works, **지금 전하기** (Ctrl+Enter, ⌘+Enter on macOS) stops its current step and continues the same request with your note; Enter still queues. A message that already waits has the same button. When the agent works on another agent's request, a line above the composer says so: the note goes into that work, and the answer still goes to the agent that asked.
- **Attach any file:** 📎 첨부 in the chat box, drag files onto the side panel, or paste files copied in a file manager (Windows and macOS). The agent gets the path, kind and size of a copy made when the message is sent; pictures still show in the log. To a remote PC the files are uploaded first. 설정 › 정리 › **첨부 폴더 비우기** removes the copies.
- **Charts and flowcharts in the chat.** An agent can write a `chart` block (bar, horizontal bar or line) or a `mermaid` flowchart (`flowchart TD` or `flowchart LR`), and the app draws it in place. Agents are told that this exists, and read the format with the tool `drawing_guide` when they need it. Mermaid's other diagrams show as code. If a block can't be drawn, you see its code with the reason, and the agent is told why on its next turn.
- **Groups:** add an **Array** (fixed size) or **Vector** (members can add members) group from the toolbar's **+ 추가** menu. Outside, a group acts as one node: its leader (★) receives every incoming request and is the only member that sends out. Inside, members talk freely and `post_group` reaches all of them.
- **Permissions:** each agent has four switches (five on Codex, see below): 파일 수정 · 명령 실행 (off: it only reads, and can't read the app's store folder, where the tokens are), 웹 검색 · 가져오기, 에이전트 만들기, and 그래프 편집 (off by default; dimmed with 백엔드를 업데이트하면 쓸 수 있어요 on a backend too old for it). Codex agents never use Codex's connected apps (Gmail, GitHub, Google Drive and so on). The backend checks once per Codex version that Codex applies these limits; if the installed Codex can't, the agent's settings and the **실행 환경 점검** card say so in amber and ask you to update it. With commands on and the web off, Claude and Antigravity agents can't use web tools but could still reach the web with a command such as `curl`. A Codex agent with commands on follows the web switch for its commands too: with the web on its commands can reach the internet (to download a model file, for example); with the web off its sandbox keeps them offline. A Codex agent also has **샌드박스 없이 실행** (off by default, shown on a backend that knows it): with commands on, it runs outside Codex's sandbox and its commands use the GPU, the network and files outside its folder with your own rights (for MLX's `No Metal device available`, say). Only you turn it on: agents can't set it with `edit_graph`, children and pasted agents never have it, and a stand-in run always uses the sandbox.
- **Agents create agents:** turn on "에이전트 만들기" for a node and it can `spawn_node` child agents (wired to it automatically, never with more permissions than it has) and `archive_node` them when done. It can also `spawn_group` / `archive_group` whole groups and `peek_log` the agents it spawned. Ask it for a separate new graph and it makes one in the same folder with `create_graph`: the graph appears in the workspace sidebar, and nothing runs there until you send one of its agents a message. Caps on agent count, children, depth and total turns are in the sidebar overview.
- **MCP server:** the app runs a local MCP server with a per-node token URL. Tools: `list_peers`, `send_message`, `notify`, `reply_message`, `cancel_request`, `drawing_guide`, plus `post_group` / `add_member` for group members and `spawn_node` / `archive_node` / `spawn_group` / `archive_group` / `peek_log` / `create_graph` for agents allowed to spawn (in a group: the leader only). `get_graph` / `edit_graph` are for agents with **그래프 편집** turned on (off by default): they read the graph and change it in one step (add agents, edit their role, instructions, model or effort, connect, disconnect, archive, restore), but never limits, permissions, or agents with more permissions than they have; each edit shows in the activity log and can be undone. `list_peers` hides archived peers unless `include_archived` is set, and reports each peer's live activity (active request, inbox length, turns, idle time, last tool, open requests) and a `limit` on a peer held back by a usage limit; sending to such a peer returns a `warning`. `cancel_request` takes back a request the agent sent, unless someone is working on it, so it can give the work to another peer; with `stop_waiting` it stops waiting for one that is being worked on. An agent answers a request only after the requests it sent for it are answered; `send_message` and `post_group` take `for_request` when a request is for another open request than the one of the turn. Each node only sees the tools it may use.
- **Request↔reply timeline:** open the **타임라인** tab in the side panel (or pick it from the toolbar's **⋯** menu) to inspect the parent→child request tree, live durations, statuses, late replies, the tokens and cost each request used (alone and including the requests it led to), and jump straight to any agent's log.
- **Always-on backend:** agents run in a background process, so closing the window does not stop them. After a crash or reboot, unfinished work can be resumed (see below).
- **Remote control (SSH):** reach another PC's backend through an SSH tunnel and use it in this window with the full UI, or in the web console.
- **From your phone:** see your agents, write to them and answer their questions in the phone's browser, through your own Tailscale network. See [From your phone](#from-your-phone-tailscale).
- **Canvas controls:** auto-layout arranges the DAG left-to-right; **화면 맞추기** (`Ctrl+0`) shows the whole graph. Zoom with a touchpad pinch, `Ctrl`+wheel or `Ctrl`+`=` / `-` (25–200 %); below 60 % cards show only the name and status.
- **Safety:** each node has a turn cap and the whole graph has a total turn cap. An agent is stopped after a period with no output. The **■** button at the top right (it reads **● N 실행 중 | ■ 정지** while agents run) or Ctrl+. stops every agent. The graph-wide turn count shows up in the toolbar only once it reaches 80% of the cap.

### First run

A PC (or remote machine) with no graph shows a setup screen instead of an example graph:

1. **작업 폴더**: pick the folder the agents work in. It is never the app's current folder; on a remote machine the folder is picked on that machine.
2. **CLI 확인**: each CLI's status, with **설치** and **로그인** where they are needed, and **↻ 다시 점검** after doing it yourself.
3. **시작하기**: a template or a single agent, showing only the runtimes that are installed, or **빈 그래프로 시작**.

An agent with no folder (none of its own, and none on the graph) fails its turn with "작업 폴더를 선택해 주세요" instead of running somewhere unexpected.

### Shortcuts

Every shortcut comes from one table (`src/editor/shortcuts.rs`): it registers the keys, decides which keys the terminal keeps for itself, and fills the in-app sheet (? or F1). **Ctrl** below is **Cmd** on macOS.

**Undo on the canvas** records only your own edits, as changes to the nodes, edges and groups they touched. Undo reverts just those changes, so agents that other agents created in the meantime stay. Items that have disappeared since are skipped and listed in the toast. An undo or redo that would delete a running agent, or one with a session, asks first in the same bar as a delete. A restored agent starts with a fresh session and log. A delete toast's **되돌리기** works only while that delete is still the next thing to undo. Typing in the sidebar is not recorded, since text fields have their own Ctrl+Z. If the backend refuses a graph change (not a dropped connection, which is retried), that graph's undo history is cleared and a toast says so. Ctrl+Z never undoes an agent's `edit_graph`: when one changes the open graph a toast says what it did, with **되돌리기** and **보기** (a second edit by the same agent while it shows turns it into "N번 바꿨어요"), and the line it leaves in that agent's activity keeps **되돌리기** for the last 20 edits. The backend undoes it and keeps what someone changed since. A settings field you are typing in keeps your text when an agent changes it, with **새 내용 보기** under it.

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
| Ctrl+Enter (message box) | **지금 전하기**: pass the text on to the work the agent is doing now. When it isn't working, the same as Enter |
| ? or F1 | Shortcut sheet |
| Ctrl+Z / Ctrl+Shift+Z / Ctrl+Y (text) | Undo / redo in text fields |
| Escape | Clear selection / cancel rename / close the palette or an open menu |
| Right-click (workspace sidebar) | Menu for a graph (rename, duplicate, delete), a folder (terminal, new graph, remove when empty) or an SSH machine |
| Right-click (a message you sent: activity log, also while it waits at the bottom, or timeline) | While it waits: pass it on to the running work (지금 전하기, while the agent works), edit it in place (수정) or cancel it (대기 취소). While the agent works on it: stop (중지, which also stops the agent's queue and its sub-agents), or stop and rewrite it. Afterwards: rewrite and send again, or send again as is. Always: copy, and copy the selection (선택 복사) when text is selected. A half-written message in the composer is set aside and comes back |
| Click a picture in a message | Open it large: the wheel or a touchpad pinch zooms, a drag moves it, Esc or a click beside it closes it |
| Click a link (log, timeline) | Open it in the browser |
| ↑ / ↓ | Move in the palette (in the terminal: input history) |
| Ctrl+0 | Fit graph in view (zooms out as needed) |
| Ctrl+= / Ctrl+- , Ctrl+wheel, touchpad pinch | Zoom the canvas (25–200 %). The level shows next to the fit button; click it for 100 % |
| Ctrl+B | Toggle workspace sidebar |
| Ctrl+I | Open / close the inbox (수신함). In it: ↑ / ↓ move between cards, 1–6 choose an option, Tab goes to the card's input, Enter sends (in the input too; Shift+Enter is a new line), Esc leaves the input, then closes |
| Ctrl+` | Open / close the built-in terminal (내장 터미널 열기/닫기): a real PowerShell session. Drag, double-click (word) or triple-click (line) selects; Ctrl+C or right-click copies a selection; Ctrl+V or right-click pastes; Ctrl+Shift+C copies everything; Shift+PgUp/PgDn scrolls. Inside the terminal, every other shortcut goes to the shell |
| Ctrl+. | Stop all |

### Notifications

The **수신함** (inbox) button at the right of the top bar (Ctrl+I, or **수신함 열기** in the palette) opens a panel beside the activity panel with everything that waits for you on every connected machine: questions agents asked you (**질문**), long usage limits (**한도**), questions an agent goes on with its default meanwhile (**기본값으로 진행 중**), errors (**오류**) and replies (**답장**). Its badge counts open questions, errors and long limits (red when there is an error, orange otherwise); a dot alone means unread replies. The panel closes only with ×, Esc or Ctrl+I.

A question card shows the agent's words in a box, its options (none is picked for you) and an input; **보내기** sends what you picked or wrote, or **알아서 해 주세요** lets the agent decide. Questions asked for one request share a card. What you type stays while the list refreshes, new questions come in or the connection drops; if the question closes meanwhile (answered elsewhere, withdrawn, its request stopped) the card says so and keeps your words with **복사** and **새 메시지로 보내기**. The same card shows in the agent's chat. Above the chat box a strip says whether your message answers the agent's questions (**질문에 답해요: …**) or goes as a new request; its button switches. An agent waiting for your answer is **질문 대기** (orange) instead of **응답 대기**.

Replies show their first three lines; opening one shows it all, and **이어서 요청하기** opens that agent's chat. Read marks are kept on this PC (`inbox.json` next to `notify.json`); **모두 읽음** marks them all. A question settled with its default shows as **기본값으로 정함** with **바꾸기**, which sends the change as a new request.

When an agent stops with an error in any loaded graph of any connected machine, a toast offers **열기** (open) and **다시 시도** (retry), and the inbox lists it under **오류** with the same buttons until it works again or you dismiss it. There is one toast per graph. An agent that is about to retry on its own is shown as **N 재시도**, not as an error, and nothing is announced for what was already there when you connect. A new question gets a toast **dev-ui가 물어봐요 · 쇼핑몰** with **답하기** (it opens the card), one per graph (**3명이 물어봐요**), unless the inbox or that agent is already open.

A usage limit that holds agents back for long (**오래 막힘**) gets one **한도** item in the inbox per limit, with when it ends and who waits, **기다리기** (wait it out: the item dims and leaves the count) and **열기** (open the agent that hit it first), and one toast. The graph's row shows **N 한도**. An agent whose request is stuck behind it gets one turn saying so, to wait or to take the work back with `cancel_request`.

Under **알림** in the overview's settings tab you can choose the events: errors (on by default), answers to your own requests (off), long usage limits (**사용 한도로 오래 멈췄을 때**, on), questions (**질문**, on), OS notifications for questions and long limits while the window is in the background (**창이 뒤에 있을 때 질문과 한도 알리기**, on: only who asks and the graph's name, never the question), and OS notifications for errors and replies (off).

### Updating the app

The card **앱 업데이트** (overview → 설정, below 알림) shows this app's version and whether a newer one is out. With **새 버전 자동 확인** (on by default) the app asks GitHub at most once a day and tells you once per new version; **지금 확인** asks right away, also when the automatic check is off. Only published releases count, and only a higher `x.y.z` than yours: the app never installs the same or a lower version.

On Windows, **업데이트** downloads the new app zip, goes ahead only if its size and the SHA-256 GitHub lists for it match, unpacks it and checks the new app's version. The card then says the version is ready and offers **다시 시작**; nothing changes before you press it, and a ready version stays ready if you close the app instead. Restarting renames the running exe to `<name>.old-<version>`, puts the new one in its place under the same name (shortcuts and pinned icons keep working) and starts it. If the new app doesn't show that it started within 20 seconds, the old one puts itself back and says **새 버전이 켜지지 않아 이전 버전으로 돌아왔어요**. Only the app restarts: the backend keeps running, so agents don't stop.

On macOS the card shows a newer version with **릴리스 보기**: download it from the release page as before (replacing the app from inside it comes later). On Linux and for an app built from source the card shows the same link and why it can't update itself.

This PC's backend is replaced with the app's build only when the app starts and no agent is working. If it still runs the previous build, the card says so in amber, and **앱 다시 시작** (pressable once the agents are idle) restarts the app to replace it.

**Going back by hand.** The new app removes the previous exe as soon as its window is up. If `<name>.old-<version>` is still next to it (it could not be removed), quit the app, rename the new exe out of the way and rename the `.old-…` file back to the exe's name. Otherwise download the previous version's zip from the [releases](https://github.com/Wooangha/graph/releases) page and extract it over the app's folder. Your graphs and settings are kept either way.

**Remote backends** are never put back to an older version. When one is newer than this app, the **원격 데몬** card says so in amber and offers **앱 업데이트** (this card, checking at once) instead of updating the remote.

### Budgets

In **개요 → 설정 → 한도와 예산**, each of the four caps has a **제한 없음** button.
It removes that cap alone; click it again to restore the previous number. Agent and group settings
have the same button for their turn caps, and agent settings for **무응답 시간 초과 (분)** too: without
a silence timeout a turn is never stopped for giving no output. Token and cost budgets still apply.
Every cap starts unlimited: in new graphs and templates, and for every agent and group added by you or
by an agent. Numbers already saved in a graph stay as they are. Turning **제한 없음** off with no
earlier number gives 16 agents, 4 children, depth 2, 200 total turns, 30 turns per agent, 60 turns
per group, and 30 minutes of silence.

Token and cost budgets are cumulative per graph, including across new tasks and app restarts.
At 80% usage the app shows an amber warning; at 100% it shows a red badge and starts no new turns.
Use **예산 늘리기** to open the budget settings, or **사용량 초기화** on the badge or budget card to
restart the graph's token and cost counters. The reset button is disabled until usage has been reported.
Loading a graph or reconnecting takes a quiet baseline; warnings appear once when a threshold is crossed
again after usage drops below it. Budget toast actions stay attached to their original backend and graph.

### Backend and app

Agents run in a **backend** process (`ai-graph daemon`), not in the window. The desktop app is a client of it:

- Opening the app attaches to the running backend, or starts one in the background if none is running.
- **Closing the app does not stop agents.** The backend also stays up when every agent is idle, so the next window (or a remote one) connects to the same work.
- Each graph is also saved to `<workspace>/.ai-graph/<id>.json`. Opening that folder in the app (or `ai-graph <folder>`, or starting the app inside it) loads its graphs automatically.
- **Resume after a restart:** if the backend stopped while agents were working (crash, reboot, `ai-graph stop`), the running turns and queued messages are saved. After a restart they are **paused**: the canvas shows a banner with **이어서 진행** (continue) or **버리기** (discard). To continue automatically instead, turn on "재시작 후 자동으로 이어서 진행" in the overview's 백엔드 card. A graph that only waits for usage limits with a known reset time, all still ahead, is never paused and goes on when they reset; it also doesn't keep an update from replacing the backend.
- **Limit turns per CLI:** to keep many agents from running one CLI at the same time, use **CLI별 동시 실행** in the settings tab's backend card, or set `max_running` in the backend's `settings.json` (or `PUT /api/settings`), e.g. `{"max_running": {"claude": 2, "codex": 1}}`. It counts every graph on that backend. Extra turns wait in their agents' queues. There is no limit by default.
- **History:** each agent's whole activity log is kept in `logs/<graph id>/<agent id>.jsonl` in the store folder. The app starts with recent entries. Click **이전 기록 더 보기** at the top of the activity log to unfold or load older entries; the file path is in that row's tooltip and right-click menu. Exporting a log as Markdown writes all of it. Once a graph has more than 500 finished requests, the oldest ones move to `requests.jsonl` in the same folder. Clearing an agent's log also empties its file, and deleting a graph deletes the folder. The first start after an update moves existing logs there; older versions of the app don't read these files.
- **Logs:** the backend writes timestamped messages to `daemon.log` in its store folder and keeps the previous run's as `daemon.log.1` (about 1 MB at most), so the log of a crash survives the restart. The app writes the technical words of an error it told you in plain ones to `app.log` there, on the computer the app runs on. **진단 복사** on the **실행 환경 점검** card (overview settings) copies versions, CLI status, save errors and the recent log, with tokens removed, for a bug report.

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

### Installing and updating CLIs

**설치** and **업데이트** on the **실행 환경 점검** card work on the machine you are looking at, also over SSH, as the user its backend runs as (no sudo). Installing downloads the vendor's own script to a file, checks it and runs it; updating runs the CLI's own `update`.

- **Agents finish first.** From the click on, no new turn of that CLI starts in any graph; the running ones finish, then the job runs, and the waiting work goes on afterwards. While it waits you can cancel it. It is stopped after 10 minutes.
- **Done means that the CLI starts.** The card shows the old and new version, or the end of the installer's output if it failed.
- The backend can't be stopped or updated while such a job runs. If it dies anyway, the next one waits for the leftover installer to end before it starts turns of that CLI, and the card says that the job was cut off.
- **로그인** opens the CLI's own login in the app's terminal; on a remote machine it shows a code or a link to open here. The card says **로그인 필요** only when the CLI itself says so, and **로그인 확인 못 함** when its answer isn't clear.

### Remote control (SSH)

**From the app.** Click **+** at the top of the workspace sidebar, choose **SSH 머신 추가** and enter the SSH target, for example `user@host`. The app opens the tunnel and lists that machine's folders and graphs in the sidebar; open one to work on it with the full UI, exactly as on that PC. **이 PC 백엔드로 돌아가기** (overview → 설정 → 백엔드) comes back. `ai-graph --remote user@host` opens the app on that machine directly.

**Into this PC.** The card **이 PC에 원격 접속** (overview → 설정) shows the command to run on the other PC, the web console URL and the access token. This PC needs a running SSH server (OpenSSH).

**By hand.** The backend only listens on `127.0.0.1`, so forward its port over SSH:

```powershell
ssh -N -L 7878:127.0.0.1:7878 user@remote-host
# Then open http://127.0.0.1:7878/?token=<token>   (ai-graph status prints the token)
```

Only the web console page takes `?token=`. Scripts that call `/api/*` must send the header `Authorization: Bearer <token>`.

Installing the backend on a Linux or macOS machine uses the release of the same version as the app, and goes ahead only if the file matches the SHA-256 that GitHub lists for it. It is installed as `~/.ai-graph/bin/ai-graph`. A newer version already there is left alone (update the app instead); `ai-graph machine install --from <path-or-url>` installs what you give. If that machine has no internet, this PC downloads the file (kept in `remote-bins/<version>/` in the store folder) and sends it over SSH.

### From your phone (Tailscale)

The phone opens Wovi in its browser. Nothing of Wovi is put on the public internet: the way in is [Tailscale](https://tailscale.com), a private network between your own devices. **Wovi doesn't install Tailscale, log in or change its settings; you do that.** The card **휴대폰에서 보기** (overview → 설정) says what is missing at each step.

**The card is about the computer you are looking at.** If your agents run on another PC that you open over SSH, open one of its graphs first: the card then says **원격 PC** and its name, and turns the phone link on there. That PC needs no desktop app. Tailscale goes on that PC and on the phone; the computer you sit at doesn't need it. Below, "the PC" is the one the card is about.

1. Install Tailscale on the PC and log in (on Linux the card shows the command, `sudo tailscale up`). Install the Tailscale app on the phone and log in **with the same account**.
2. On the card, press **켜기**. It shows one command, like `tailscale serve --bg --https=443 http://127.0.0.1:7879`, with `sudo` in front on Linux, where Tailscale lets only root change this. Copy it and run it once in a terminal **on the PC**: **터미널 열기** opens one there, also over SSH. The first time, Tailscale may ask you to allow HTTPS; **the PC's name is then in a public certificate log**, so rename it in Tailscale first if the name tells too much.
3. When the card says **준비됐어요**, press **휴대폰 연결** and point the phone's camera at the QR code. On the phone, press **연결하기**. The code works once, for five minutes. You can also open the address on the phone and type the eight letters.

**On the phone:** the first screen is about what you asked for, not a list of agents. Above is one sentence on how things are. Under it are agents that stopped with an error, the questions that wait for you (pick an answer, then **보내기**; **자세히** shows all of it), answers you haven't opened on this phone (**새 답**), what is being worked on and by whom (**지금 하는 일**), and earlier answers. An orange line and ring mean that an agent is at work right now.

- **At the bottom:** **홈**, a box to speak to the agent you spoke to last (the small face in it picks another), and **그래프**.
- **그래프**: who is connected to whom, laid out again to fit the phone: mostly one in the middle and the others around it, else in a ring or in rows. A group is one place. Tap a face to see who gives it work and whom it gives work to, then an agent's row below to open its chat. Below are the work going on, the agents at rest and the archived ones. Editing the graph stays on the PC.
- **Another graph:** tap the name at the top. The number beside it counts new answers in the others. A graph that isn't open is only shown until you press **열기**.
- **⋯** has **주고받은 일 모두 보기** (every request, newest first) and **모두 중지**. In a chat it has **그래프에서 보기** and **하던 일 중지**, which stops that agent; it first shows what it was asked to do.
- **In a chat** an answer opens at its first line. What was done before it is one line that you can open, and while others work for the agent a card shows who does what: tap one to go to its chat. **맨 아래로** (the round button while the box is empty) leads to the end. Photos you sent from this phone show as small pictures; the pictures stay on this phone only, for 30 days.
- **How an answer came about:** when others worked on it, the line above it says so (like **head와 7명이 12분 동안 했어요**). Tap it, or **끝난 일 N개** while the work goes on, to see who worked when, and every piece of work with who gave it to whom and how long it took. Tap one, then **대화 보기**, for that agent's chat.

Answers show headings, lists, tables and code as in the app. **답 복사** under an answer copies all of it, and **복사** on a code block only the code. **실행 정보** shows the model and the cost (for Codex and Antigravity, the tokens used). Flowcharts are drawn, and **크게 보기** opens one on the whole screen; charts show as a table. **원문 보기** shows the source text of both. Only links to web pages open; pictures from the web are links too, so that nothing is loaded from other servers until you tap. In Chrome on Android, **⋯ → 홈 화면에 추가** puts Wovi on the home screen.

**A connected phone can run commands on the PC.** It has no terminal and can't change settings, but it can tell an agent what to do, and an agent with **명령 실행** runs commands and reads files as you. Connect only your own phone, and keep it locked.

- **Sending files:** **＋** next to the message box takes a photo, or attaches photos and files: up to 10 in a message, 20 MB each and 50 MB together. Large photos are made smaller first; **파일 고르기** sends them as they are. They go to the PC in small pieces while you write, and go on after the connection was lost. The phone can't open files of the PC: attachments show by name only.
- **Passing words on now:** while the agent works, **지금 전하기** above the message box adds what you wrote to the running work, as in the app. **보내기** makes it wait until the work is done.
- **What you were writing** stays on the phone for a week, also when you close the page. Disconnecting deletes it.
- **Disconnecting:** **끊기** next to the phone on the card works at once. On the phone it is **⋯ → 이 기기 연결 끊기** on the first screen. What the phone already did stays done, and messages it left waiting still run. A phone that isn't used for 30 days is disconnected.
- **Lost phone:** the card's **도움말** has the steps.
- **Turning it off:** **끄기** closes the port. Run the command that the card then shows, too: otherwise the way stays open in your Tailscale network for whatever program uses that port next.
- **How it is kept apart:** phones get a port of their own (`127.0.0.1:7879`), which is open only while this is on. It takes the tokens of connected phones, never the access token of the PC, and answers only what the phone's screens need. If Tailscale opens that address to the internet (Funnel), Wovi refuses every request and says so on the card.
- **Messages in the app:** a new phone, an address open to the internet and a port that changed are told for the computer on screen and for this PC, not for other remote PCs. Phones of those are still refused if their address opens to the internet.
- The PC must be awake, and Tailscale on at both ends. The app can be closed.

### Build from source

You need a recent stable Rust (1.95 or later; `rustup update stable`). On Windows both toolchains work: GNU (set up in `.cargo/config.toml`, linking with rustup's bundled lld) and MSVC. On macOS you also need Apple's command line tools (`xcode-select --install`). At run time, `claude`, `codex` and/or `agy` must be installed and logged in; `agy` is found on PATH or in `%LOCALAPPDATA%\agy\bin`.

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

## Glossary (Korean UI labels)

| Label | English |
|---|---|
| 개요 · 타임라인 · 사용량 · 설정 | Overview · timeline · usage · settings (tabs of the side panel when nothing is selected) |
| 활동 | Activity: an agent's live log and chat |
| + 추가 | Add an agent or a group |
| 작업 폴더 | Work folder |
| 연결 | Edge between two agents |
| 요청 · 답장 | Request · reply |
| 그룹 · 리더 · 멤버 | Group · leader · member |
| 역할 · 지시사항 | Role (what other agents see) · instructions (system prompt) |
| 실행 환경 | Runtime: the CLI an agent runs on |
| 모델 · 생각 강도 | Model · reasoning effort |
| 권한: 파일 수정 · 명령 실행 / 웹 검색 · 가져오기 / 에이전트 만들기 / 그래프 편집 / 샌드박스 없이 실행 | Permissions: edit files and run commands / search and fetch the web / create agents / edit the graph / run without the sandbox (Codex) |
| 턴 | Turn: one run of the CLI |
| 대기 · 실행 중 · 응답 대기 · 오류 · 보관 | Idle · running · waiting for replies · error · archived |
| 질문 · 질문 대기 | A question an agent asks you · an agent waiting for your answer |
| N 재시도 | N agents will retry on their own |
| 오래 막힘 · N 한도 | Long usage-limit wait (the reset is over an hour away, or unknown for 30 minutes) · N agents in one |
| 새 세션 | New session: forget the conversation so far |
| 다시 시도 | Retry |
| 정지 · 중지 | Stop |
| 이어서 진행 · 버리기 | Continue · discard (work paused by a restart) |
| 한도와 예산 · 예산 늘리기 · 사용량 초기화 | Limits and budget · raise the budget · reset usage |
| 계정 한도 | Account limits of the CLIs |
| 한도 초기화 | Codex usage-limit resets saved to the account |
| 수신함 | Inbox: questions, limits, errors and replies waiting for you |
| 프리셋 · 템플릿 | Preset (a saved agent) · template (a starter graph) |
| 자동 정렬 · 화면 맞추기 | Auto layout · fit to view |
| 되돌리기 | Undo |
| 백엔드 · 백엔드 종료 | Backend · stop the backend |
| SSH 머신 추가 · 이 PC에 원격 접속 · 원격 백엔드 종료 | Add an SSH machine · remote access to this PC · stop the remote backend |
| 휴대폰에서 보기 · 휴대폰 연결 · 끊기 | See it on your phone (the card) · connect a phone · disconnect it |
| 홈 · 그래프 · 주고받은 일 (phone) | What you asked for and how it goes · who is connected to whom · every request |
| 새 답 · 지금 하는 일 · 지난 답 (phone) | Answers not opened on this phone · what is being worked on · earlier answers |
| 끝난 일 · 맡긴 일 · 대화 보기 (phone) | Work that others finished for an answer · work given to others · open that agent's chat |
| 연결하기 · 이 기기 연결 끊기 | On the phone: connect · disconnect this device |
| 사진 찍기 · 사진 고르기 · 파일 고르기 | On the phone (＋): take a photo · choose photos · choose files |
| 답 복사 · 복사 · 실행 정보 | On the phone: copy an answer · copy its code · show its model and cost, or tokens |
| 크게 보기 · 원문 보기 · 홈 화면에 추가 | On the phone: a flowchart on the whole screen · show the source text · add Wovi to the home screen |
| 실행 환경 점검 · 다시 점검 · 진단 복사 | Environment check · check again · copy diagnostics |
| 설치 · 업데이트 · 로그인 (필요) | Install · update · log in (needed) |

## Roadmap

- Direct API runtime
- In-app approval prompts for risky tool calls
- Optional git worktree per agent
