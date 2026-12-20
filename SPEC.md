# Wovi — Multi-Agent Graph Spec

A desktop app (Rust/GPUI) that connects agents as nodes in a directed graph and lets them talk to each other.

## 1. Model

- **Node = agent** (or group). Connections form a **DAG**; edges that create a cycle are rejected.
- Node fields: `id, name, description, system_prompt, runtime(claude_cli|codex_cli|agy), model, workdir, allow_shell, allow_web, allow_spawn, allow_edit_graph, archived, spawned_by, spawn_depth, group, max_turns, timeout_min, session_id`
  - `allow_web`: the agent may search and fetch the web (on by default).
  - `allow_edit_graph`: the agent may read and change its graph with `get_graph`/`edit_graph` (**그래프 편집**, off by default and for every agent an agent makes).
- Groups are stored separately: `{ id, kind(array|vector), name, description, members[], max_members, max_turns }`. Members stay ordinary agents with a `group` reference; `members[0]` is the leader. Agent and group ids share one id space, and an edge endpoint is either an ungrouped agent or a group (never a member).
- Node kinds
  - `agent`: a single agent
  - `array`: a fixed-size group `[agent, ...]` (v0.2)
  - `vector`: a variable-size group `[agent, ...]`; members can add members up to a cap (v0.2)
- Group boundary: requests coming into a group (`X → group`) and going out of it (`group → Y`) are handled **only by the leader (member[0])**. Inside the group, members may `send_message` to each other freely, and `post_group(content, mentions?)` sends one request per addressed member (all members when `mentions` is empty or `@all`). Each copy is an ordinary request, child of the poster's active request (or of the one `for_request` names), so replies come back as new turns. Groups have their own turn cap (turns of all members per user task). A message addressed to a group (by id or name) goes to its leader.
- **The user is not a node.** The user can send a request to any node regardless of edges, and the reply arrives in that node's chat panel.

## 2. Messaging

- With `a → b`, only a can send b a new request (`send_message`). b can only answer requests it received (`reply_message`).
- Envelope: `{ request_id, correlation_id(parent request), from, to, type(request|reply|late_reply|system_error), content, created_at }`
- **Sender authentication**: each node gets its own MCP endpoint (`/mcp/<node token>`). `from` is not a tool argument; the server fills it in from the token, and checks edges and request ownership on the server side.
- MCP tools
  - `list_peers(include_archived?)` — the nodes this node can send to (id, name, description, status). Archived peers are hidden unless `include_archived` is true. Each peer also reports live activity: `active_request`, `inbox_len`, `turns`/`max_turns`, `idle_for_s`, `last_tool`, and `open_requests_from_me`.
  - `send_message(target, content, for_request?)` — async send; returns a `request_id` immediately. `for_request` puts it under another open request the sender received and has read (refused otherwise); without it, it goes under the turn's request
  - `notify(target, content, ttl_min?)` — an FYI: no request, no turn, no reply; prepended to the receiver's next turn
  - `reply_message(request_id, content)` — answers a request this node received. Refused while requests sent for it are open or a reply for it waits unread (§3)
  - `cancel_request(request_id, reason?, stop_waiting?)` — takes back an open request this node sent, with every open request under it: they close (`cancelled`, the ones under it `interrupted`) and leave every inbox, and the parent's pending count drops. No reply turn follows. Refused for a request the caller didn't send or that is closed, and while an agent is running any of them. The receiver logs the reason and is told at the top of its next turn not to continue it. With `stop_waiting: true`, a request someone is running is let go instead: it stays open and its work goes on, but its parent link becomes "gone" and the parent's pending count drops, so the parent no longer waits for it (and gets a finishing turn if nothing else would answer it). Its reply is only logged. For a request nobody is running, `stop_waiting` cancels as above.
  - `post_group(content, mentions?, fyi?, ttl_min?, for_request?)` — group members only; `fyi: true` leaves notices instead of requests; `for_request` as for `send_message` (not with `fyi`)
  - `add_member(name, description, system_prompt?, runtime?, model?, allow_shell?)` — vector-group members only, up to `max_members`
  - `spawn_node(name, description, system_prompt?, runtime?, model?, allow_shell?, allow_spawn?)` — agents with `allow_spawn` (in a group: the leader only)
  - `archive_node(target)` — only agents the caller spawned
  - `spawn_group(kind, description, name?, members?, max_members?, max_turns?)` — creates a vector/array group wired to the caller; same spawn permission as `spawn_node` (in a group: the leader only)
  - `archive_group(target)` — stops and archives every member of a group the caller created
  - `peek_log(target, limit?)` — recent log entries (each summarized to 300 chars) of an agent the caller spawned; `limit` defaults to 10, max 50
  - `create_graph(name, agents?, groups?, edges?)` — creates a separate graph in the caller's work folder; same permission as `spawn_node`. Agents have `spawn_node`'s fields, groups `spawn_group`'s, and edges are `[from, to]` pairs of names
  - `get_graph(agents?)` — the caller's graph: agents (id, role, runtime, model, effort, permissions, group, status, `editable`/`why_not`), groups, edges, `rev`, live-agent count and cap; `agents` names the ones whose full system prompt to include. No tokens, session ids, positions, costs or logs. Only for agents with **그래프 편집** (`allow_edit_graph`, off by default)
  - `edit_graph(rev, changes)` — 1–50 changes applied in order, all or none: `add_agent`, `update_agent` (name, description, system prompt, model, effort), `archive_agent`, `restore_agent`, `add_edge`, `remove_edge`. Refused when something it touches changed since `rev`. Same permission as `get_graph` (docs/graph-edit-mcp-spec.md)
- `tools/list` shows each node only the tools it may use; calls to hidden tools are rejected server-side too.

## 3. Execution (async inbox + wake-up)

- **One turn at a time per node**, with a FIFO inbox. Messages that arrive mid-turn (user chat included) wait in the inbox.
- **Each turn handles exactly one new request** (`active_request`). A reply from a child node goes into a turn for the request that was waiting on it.
- A child request is tagged automatically with the parent request ID (`correlation_id`) at send time, so each request's **pending child count** can be computed.
- **Auto wake-up**: when a message lands in the inbox of an idle or waiting node, the node resumes its saved session (`session_id`) and runs a turn.
- New requests run even while a node is waiting (each turn binds its own `active_request`).
- **Reply rules**
  - Calling `reply_message(R)` closes R.
  - **A request is answered only after the requests sent for it.** While R has an open child request (a request sent while handling R, `post_group` copies included; not `notify` or FYIs), or a reply for R waits unread in the inbox, `reply_message(R)` is refused: the tool result lists each open child and where it stands (being worked on, waiting for its own children, held by a usage limit until a time, queued), and nothing is sent. The turn's last text isn't sent either. Only direct children count, and they are counted from the open requests themselves (the same count for `reply_message`, the automatic answer, the turn-end line and the `pending` count a saved state is loaded with). The ways out: the children's replies, their errors or deadlines (`[timeout]`), `cancel_request`, `cancel_request(id, stop_waiting: true)`, and the user's stop.
  - The rule holds per request: another request the node got while R waits has no open children of its own and is answered at once. A request sent in a turn belongs to that turn's request, unless `for_request` names another open request the node received and has read: then that one waits for it, and a turn queued to finish that one is taken back (its reply starts the turn that answers it).
  - If the turn ends without a reply call **and R has no open child requests and no unread child reply in the inbox**, the turn's last text is sent as the reply automatically (user chat works the same way). (A child can answer before the sender's turn ends; that reply is still unread, so the interim text must not close R.)
  - If child requests are still open, the node stays **waiting**, and the turn's end leaves `req R: 답장 N개를 기다려요 (…) · 다 오면 이어서 답해요` in its log (the first three by id, then `외 k개`). Every reply turn that still waits leaves it again.
- **Timeouts**
  - Measured as **time without activity while running** (`timeout_min`, per node). The timer stops while waiting. It starts unlimited (`u32::MAX`, see Caps): silence alone then never stops a turn. Turned off without an earlier number, it is 30 min.
  - On timeout, the process is stopped and a `system_error` goes back to the requester.
  - A turn that keeps producing output has no total time limit by default. A node's `max_turn_wall_min` above 0 sets one (the turn is stopped at that many minutes). Older backends read 0 as three times `timeout_min` and still stop such a turn there.
  - A reply that arrives after a timeout is delivered as `late_reply`. It doesn't affect the original request's pending count, and it does not wake the node (log only).
- **Late replies**: a reply whose parent request is already closed.
  - If the sender closed that parent itself by answering it (possible only in a state saved by an older version, or for a request sent after the parent was answered), the reply still wakes the sender with a new turn. The prompt names the parent and says it is closed; that turn is not sent anywhere as an automatic answer.
  - If the parent was closed by a timeout, a stop, an error or a cancel, if the user stopped the sender, or if the sender is archived, the reply is only logged.
  - A reply to a request the sender stopped waiting for (`stop_waiting`, or the user stopped the sender) is only logged, as one nobody waits for.
  - If the turn can't start (a turn or budget limit), the reply's text is logged with the reason.
- **Usage limits** (blocks, shared by every graph of the backend):
  - A Codex or Claude quota failure with a known reset time blocks that account (Claude's weekly Opus or Sonnet limit: only agents of that model family). Antigravity failures and backoffs with no known time block nothing; only that agent waits.
  - A blocked agent with work starts no turn and waits like a quota retry (`retry`, not `error`). Its inbox is untouched, so unstarted requests can still be edited or cancelled. At the reset time one agent probes first; its success, or 2 min (or first output) without a quota failure, clears the block, and so does a success of the same scope in any graph. `지금 재시도` or a user message makes that agent probe now.
  - `list_peers` adds `limit` (`until`, `in`, `window`, `runtime`, `known`) to a held peer and a top-level `runtimes`. `send_message` and `post_group` to a blocked peer still send, and return a `warning`.
  - **Status notice**: when a long block (reset over 60 min away, or unknown time for 30 min) holds a request that another agent sent, that sender gets one turn per block, `[status of your request N, from system …]`, to wait or `cancel_request`. The request stays open, the parent's pending count is unchanged, and the notice is neither a reply (no auto-reply, not in inbox counts) nor kept if the request (or the one it was sent for) closed or started meanwhile. None for the user's requests or ones sent with a `warning`. A request left waiting for nothing after a `cancel_request` (pending 0) gets a short turn asking its agent to finish it (`Request N waits for nothing now …`), not the request again.
- **Interrupt/stop**: kills the CLI process. If a `session_id` exists, the next turn resumes it; otherwise a new session starts.
- Context is stateful by default (the CLI's own sessions and summarization).
- Working folder: set per node (`workdir`). git worktree isolation is a v0.3 option.

## 4. Permissions (v0.1 defaults)

- **Our MCP tools (`list_peers`, `send_message`, `reply_message`) are always allowed.**
- Claude CLI: `--permission-mode acceptEdits`, plus an allowed-tools list (read, search, edit, write; Bash only when shell is enabled), and `--strict-mcp-config` to load only our MCP server.
- Codex CLI: `sandbox_mode = workspace-write` (`read-only` when shell/edits are off; `danger-full-access` for a node with shell on and the user's `no_sandbox` switch, which then gets no `network_access=true`, see `docs/security-gaps-spec.md` 8), `approval_policy = never`. Three more groups of `-c` settings, each passed only when the backend's check of the installed Codex found it works (`guards` in `/api/health`; see `docs/security-gaps-spec.md`): a read-only node gets a permission profile that denies the store folder (tokens, other graphs' logs), a node without the web gets `web_search="disabled"` and no network in the sandbox, a node with commands and the web gets `sandbox_workspace_write.network_access=true` (its commands may go online, as on Claude; passed when the web group's check found Codex knows the key), and every node gets `features.apps=false` (no connected apps such as Gmail or GitHub). The check runs `codex debug prompt-input` and `codex sandbox`, which use no account, once per Codex executable (path, modified time, size).
- Antigravity (ACP): only a node with both commands and the web opens in `auto` mode; every other one opens in `default`, so agy asks before each tool. The app then refuses any mode switch, any read into the store, and, without the web, web tools and every tool kind it doesn't know. Each refusal is logged with its reason.
- A node that may run commands is trusted with this PC: on Claude and Antigravity, turning the web off blocks the web tools, not a command such as `curl`.
- (v0.3) Claude `--permission-prompt-tool` → approval prompt in the app (needs-approval badge).

## 5. Dynamic creation and safety (v0.3)

- An agent creates a node → `base → new` edge is added automatically, no user approval (`base` is the agent, or its group when the leader spawns). The editor never overwrites the backend's graph: it saves `PUT /graph` with `changes` (a list of `{save_id, diff}`, each applied or refused on its own, answered in `results`, a repeated `save_id` answered again and not applied twice), and the backend merges them into its graph under one lock, so what agents did meanwhile stays. An older editor sends the whole `graph` with the `seen_rev` it was based on; the backend works out what it changed from its in-memory change history (200 entries, `graph_rev`, never lower after a restart). New agents and groups take ids from a range the editor got from `POST /api/g/{id}/reserve_ids` (`{"start": N, "count": 100}`; the backend saves the id watermark before answering).
- Caps (`limits`, editable in the sidebar): live agents in total, live children per agent, creation depth, turns per graph per user task; plus turns per node and per group, and the node's silence timeout. Each of these seven caps can independently be unlimited, stored as `u32::MAX` in its existing numeric field, and every one starts unlimited: new graphs, templates, agents and groups (in the app, `spawn_node`, `spawn_group`, `create_graph`, `edit_graph`) and fields missing from a file. An agent made by an agent still takes its maker's turn cap and timeout. Optional `…_before` fields retain the previous finite value for restoring the cap; older readers ignore them. Turned off without one, a cap gets 16, 4, 2, 200, 30, 60 and 30 minutes. Numbers already saved stay. Token and cost budgets still apply. Creation instructions and `list_peers.creation_limits` describe unlimited creation caps in words; `list_peers` and `spawn_group` return `null` for an unlimited `max_turns`, while mirror/state JSON keeps numeric limits. Token usage is shown per node; cost only when the runtime reports it.
- `create_graph` makes a whole graph instead of children: the backend stores it in the caller's folder, laid out and with the caller's limits and default models, and the user finds it in the graph list. Its agents get at most the caller's permissions, but they are not its children or peers: nothing runs there until the user sends one of them a message. Anything wrong in the arguments (an unknown field, two equal names, a cycle) is refused and stores nothing, and so is a name that another graph in the folder has.
- `edit_graph` can't borrow permissions (checked on every call, against the graph before it): it can't change an agent that has a permission the caller lacks or works in another folder, nor that agent's edges; nor change an agent from which such an agent can be reached, or which can reach it, unless the caller is connected to it the same way; nor give a new agent more than the caller has; nor change the caller's own role or instructions or archive itself. Names are one line of at most 60 characters, roles 500. New agents never get `allow_edit_graph`; they take the caller's spawn depth and count toward the agent cap, not toward its children. Each edit is logged on the caller and on every agent it changed (the old and new text in the entry's `details`), and the last 20 are listed in `/mirror` as `graph_edits` and can be undone with `POST /api/graph_undo {"id": N}`, which keeps what someone changed since and tells the agent at its next turn.
- Created nodes inherit at most their parent's permissions. Finished nodes are kept as `archived`. Stopping a node stops its children (cascade); **Kill All** is always available.

## 6. Observability and persistence

- Status badges: `idle / running / waiting / needs-approval / error / archived`
- Clicking a node shows its live log (requests received, thinking, tool calls, replies) and a chat box.
- Saved: graph, node settings, `session_id`, logs, plus each node's running and queued inbox items (`queues`) and turn counters. After a backend restart that work is restored **paused**: the user continues it (running turns resume with a note, open requests nobody holds are re-queued) or discards it (open requests become `interrupted`). The `auto_resume` setting continues it without asking.
- Usage-limit blocks are saved in `runtime-blocks.json` in the store folder and read before any graph loads; expired ones are dropped. A graph whose only open work waits for known-time limits, all still in the future, is never paused on restart and counts as `replaceable` (`POST /api/shutdown {"if_replaceable": true}` stops the backend only when every graph is, else 409 `busy`). If a reset passed while the backend was off, or other work remains, `auto_resume` decides as above.
- `/api/graphs` reports `blocks` (with the agents each one `held`, and `waiting` once the user chose to wait it out via `POST /api/blocks/{runtime}/{scope}/wait`) and per graph `limited` (agents in a long block). `GET /api/quota` gives the three CLIs' account limits as that backend reads them, also without a GUI.
- Each graph is mirrored to `<workspace>/.ai-graph/<id>.json` (`ai-graph/graph-v1`, no session ids). Opening a workspace imports graphs found there.
- A user message is logged when it is sent and logged again, under the same request id, when its turn starts or when it leaves the queue without one; readers keep only the newest entry. The log therefore has each message where its work begins.

## 7. Roadmap

- **v0.1 (done)**: `agent` kind, DAG check, Claude/Codex CLI adapters (resume), async inbox, auto wake-up, auto-reply fallback, timeouts, authenticated per-node MCP server, persistence, UI (canvas, live log, chat, status, turn caps, stop all)
- **v0.2 (done)**: `array`/`vector` groups (leader rule, `post_group`, `add_member`, group turn cap, group frames in the UI), request↔reply timeline view
- **v0.3 (done)**: dynamic node creation and caps, permission inheritance, archive, cascade stop, Antigravity (`agy`) runtime. Still open: API runtime, approval UI, worktree option
- **v0.4 (done)**: backend/front split. `ai-graph daemon` owns every graph's runtime and serves the HTTP API on 127.0.0.1 (`/api/graphs`, `/api/store/{op}`, `/api/settings`, `/api/shutdown`, `/api/g/{graph}/…`, long-poll `mirror`). The desktop app keeps a mirror runtime per shown graph and sends every action to the backend; closing it never stops agents, and the backend never exits on idle. Remote backends work the same way through an SSH tunnel. Opt-in resume after restart; workspace graph files; per-runtime model/effort profiles for delegation.
