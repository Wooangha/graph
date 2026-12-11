The panel's final list of 30 AI Graph improvements is below, ranked by user value per effort.

**How we got here:** codex proposed 15 ideas, agy 16 and I (claude) 12. All of us critiqued the lists. agy sent a detailed critique and codex a short one, focused on three points: check the budget before the next turn rather than a live cost cap, keep the group feed separate from group-structure changes, and state when each setting takes effect per runtime.

**Checked in the code:** I confirmed the main claims myself:
- `send_chat` clears the input before `user_message` is accepted (`editor/mod.rs:1127`).
- `MAX_LOG_ENTRIES=2000` drops old entries (`runtime/types.rs:12`), and the UI shows only the last 400 (`LOG_RENDER_MAX`).
- Saving calls `sync_all` and a retry `sleep` (`store.rs:144,178`), reached from the 2-second autosave, which agy places on the UI thread.
- The 18px navigator × (`nav.rs:464`) deletes a graph on one click.
- "모든 세션 초기화" has no confirmation.

All five excluded topics (a)–(e) are left out. Sizes: S < 1 day, M a few days, L a week or more. Only one L item made the list (#30).

---

### Tier 1: cheap, high value (S)

**1. Keep a separate chat draft per node, and show who will receive it** (codex C1, agy A15)
- **Problem:** There is one `chat` and one `pending_images` for all nodes. A draft written for node A is still there after you select node B, so it is easy to send it to the wrong agent.
- **Change:** Store the draft and attachments per (graph, node). Put "To: {name}" in the composer, or "To: group → leader name" for a group.
- **Files:** `editor/mod.rs`, `editor/activity.rs`
- **Size:** S
- **Acceptance check:** Type in A, select B: the composer is empty. Go back to A: the text and images are restored. The recipient label is always shown.

**2. Don't clear the input until the send is accepted** (codex C2)
- **Problem:** `send_chat` clears the input before `user_message` runs. A rejected send (for example to an archived node) loses the text.
- **Change:** `user_message` returns `Result<request_id>`. Clear the input only on success. On failure, keep the text and show the reason inline. When the node is busy, show "Queued · request #N".
- **Files:** `editor/mod.rs`, `runtime/mod.rs`
- **Size:** S
- **Acceptance check:** Sending to an archived node keeps the text and shows the error. Sending to a busy node shows the queued confirmation.

**3. Only auto-scroll the log when you're already at the bottom** (codex C3, agy A6)
- **Problem:** `render_activity` calls `scroll_to_bottom()` on every new log entry. Anyone reading older entries gets pulled away.
- **Change:** Follow new entries only when the view is near the bottom. Otherwise show a "↓ N new" button. Remember the scroll position per node.
- **Files:** `editor/activity.rs`
- **Size:** S
- **Acceptance check:** Scroll up while an agent is running: the view stays put and the counter goes up.

**4. Two-step confirmation for destructive actions** (agy A2, claude K2)
- **Problem:** These all act on one click:
  - the navigator × that deletes a graph file, sitting next to ✎
  - Backspace on the canvas, which deletes a node even while it is running
  - 모든 세션 초기화, 로그 지우기, 보관 삭제 and deleting a group
- **Change:** An inline "Really delete? [Confirm] [Cancel]" step. Its text says what will be lost: running agents, their logs, and their sessions.
- **Files:** `editor/nav.rs`, `editor/sidebar.rs`, `editor/canvas.rs`, `editor/mod.rs`
- **Size:** S
- **Acceptance check:** No destructive action happens on a single click or key press. The confirm text lists running agents when there are any.

**5. A notification stack with severity, so errors aren't overwritten** (agy A16)
- **Problem:** `notice` is a single `Option<String>`. A new info message replaces an earlier error, and info messages stay on screen until closed by hand.
- **Change:** A stack of up to 3 toasts. Info toasts close after 5 s; errors stay until dismissed.
- **Files:** `editor/mod.rs`, `editor/canvas.rs`
- **Size:** S
- **Acceptance check:** Trigger an autosave error, then a paste notice: both are visible.

**6. Show errors on node cards and in navigator badges** (agy A12 and A16)
- **Problem:**
  - `render_node` shows nothing for `Status::Error`.
  - The navigator's `badge_for` shows only one state, in the order running > waiting > error, so one agent running hides another agent's error.
- **Change:** Show a one-line summary of the last error on the node card. Show an error count next to the running/waiting state in the navigator.
- **Files:** `editor/canvas.rs`, `editor/nav.rs`
- **Size:** S
- **Acceptance check:** A background graph with one running agent and one failed agent shows both states.

**7. Validate settings fields and prevent duplicate names** (codex C8, agy A15)
- **Problem:** Numeric fields silently ignore values that don't parse, so the screen and the real setting disagree. Duplicate names make `Graph::resolve` send messages to the first match.
- **Change:** Validate when the user confirms a value and show the value actually applied. Block duplicate or empty node and group names.
- **Files:** `editor/mod.rs` (`rebuild_fields`), `editor/sidebar.rs`, `model.rs`
- **Size:** S
- **Acceptance check:** Typing "abc" in max turns shows an inline error. Creating a second node with an existing name is refused.

**8. Say when a settings change takes effect** (agy A15, codex C12 phase 1)
- **Problem:**
  - Codex and agy only read the system prompt on the first turn.
  - Turning the permission toggle off doesn't change a CLI that is already running.
  - Changing the runtime discards the session without warning.
- **Change:** Add a badge per field and per runtime: "Applies from the next new session [Start new session now]" or "Applies next turn". Warn before a runtime change discards the session.
- **Files:** `editor/sidebar.rs`, `runtime/mod.rs`
- **Size:** S
- **Acceptance check:** Editing the prompt of a codex node that already has a session shows the badge, and the button resets that node's session.

**9. Show running time and how long until the idle timeout** (claude K9)
- **Problem:** Agents are killed after `timeout_min` without output, with no warning beforehand.
- **Change:** A running node shows elapsed time and "No output for 12m / 30m". It turns amber at 75%.
- **Files:** `editor/canvas.rs`, `editor/activity.rs`
- **Size:** S
- **Acceptance check:** A silent running agent's countdown shows on its card and in the log header.

**10. Load older log entries, show what was dropped, and export to Markdown** (agy A6, codex C10, claude K11)
- **Problem:** The UI shows only the last 400 entries, and the runtime drops the oldest 200 once it passes 2000, all silently. There is also no way to share a conversation.
- **Change:** Show "N older entries hidden · load more" at the top of the log. Show a "N dropped (limit 2000)" note. Add "Export as Markdown" for a node's log or a single request thread.
- **Files:** `editor/activity.rs`, `editor/theme.rs`, `runtime/types.rs`
- **Size:** S
- **Acceptance check:** A log of 1000 entries can be paged back to the first entry. The exported .md opens with the messages in the right order.

**11. Duplicate a node (Ctrl+D) and show edge × only on hover** (agy A4)
- **Problem:** A configured node can't be copied. Every edge shows a × all the time, which is cluttered and easy to click by mistake.
- **Change:** Ctrl+D or a panel button duplicates the node with a unique name and an offset position, without its session or log. Show the edge × only on hover or when the edge is selected.
- **Files:** `editor/canvas.rs`, `editor/mod.rs`, `model.rs`
- **Size:** S
- **Acceptance check:** The duplicate has the same prompt, model and permissions, no session, and a unique name.

**12. A shortcut cheat sheet (`?`) and shortcut hints on buttons** (agy A14, codex C14)
- **Problem:** Ctrl+., Ctrl+B, Ctrl+0 and Ctrl+` are only documented in README.
- **Change:** `?` or a toolbar button opens a shortcut list. Tooltips on the main buttons show their shortcuts.
- **Files:** `editor/mod.rs`, `editor/sidebar.rs`
- **Size:** S
- **Acceptance check:** Every binding in `bind_keys` appears in the cheat sheet.

**13. A retry button on failed requests** (agy A12)
- **Problem:** To resend after an error, the user has to copy the message and send it again by hand.
- **Change:** Error and timeout cards in the log get "↻ Retry". It creates a new request with the same content, only when the user clicks it.
- **Files:** `editor/activity.rs`, `runtime/mod.rs`
- **Size:** S
- **Acceptance check:** Retrying a timed-out request sends a new request with a new id and the same text.

### Tier 2: high value, moderate effort (S–M)

**14. Move autosave off the UI thread** (agy A7, codex C4)
- **Problem:** According to agy, the 2-second autosave clones the full logs, runs `to_vec_pretty`, `sync_all` and the rename retry `sleep` on the GPUI thread. With large logs, typing stutters.
- **Change:** Take a snapshot on the UI thread, then serialize and write it on a background writer thread. Keep the existing atomic rename.
- **Files:** `editor/mod.rs`, `store.rs`
- **Size:** M
- **Acceptance check:** With a 2000-entry log on each of 5 agents, the UI frame time stays steady while autosave runs.

**15. Show save status and failures for every graph** (codex C4)
- **Problem:** Save failures for background graphs are ignored. The user can't tell whether their work has been saved.
- **Change:** Show "Saved hh:mm" or an error badge per graph in the navigator. Add retry and "export to file" when saving fails.
- **Files:** `editor/nav.rs`, `editor/mod.rs`, `store.rs`
- **Size:** S
- **Acceptance check:** Make the store read-only: the badge shows the error and retry works once the store is writable again.

**16. Cache parsed Markdown in the log** (agy A7)
- **Problem:** Up to 400 cards are re-parsed every time anything is added to the log.
- **Change:** Cache parsed blocks by `(seq, content hash)`.
- **Files:** `editor/markdown.rs`, `editor/activity.rs`
- **Size:** S
- **Acceptance check:** Profiling shows no re-parsing of unchanged entries when a new entry arrives.

**17. Readable tool logs and a live "working" card** (agy A8a)
- **Problem:** `cli.rs` cuts thinking to 600 characters and tool results to 300 when it records them, so "show full result" isn't the full result. `tool_brief` shows raw JSON.
- **Change:**
  - Keep about 4–8 KB per tool result and shorten only in the preview.
  - Write readable summaries such as "Read src/main.rs" or "→ codex: …".
  - Add a card at the bottom of the log: "Working · {last tool} · {elapsed} [■ Stop]".
- **Files:** `runtime/cli.rs`, `runtime/acp.rs`, `editor/activity.rs`
- **Size:** S–M
- **Acceptance check:** Expanding a 2 KB tool result shows all of it. A Bash call reads as "$ cargo build".

**18. Check that CLIs are installed and logged in, and explain errors** (codex C7, agy A12, claude K6)
- **Problem:** A missing or logged-out CLI only shows up after the first message, as raw text like "실행 실패: program not found" or "exit code Some(1)".
- **Change:** At startup, check the path and version of claude, codex and agy in the background, plus whether the workdir exists. Mark unavailable runtime chips and toolbar buttons. Group errors into not installed, auth, rate limit/quota and missing folder, each with a fix such as "Open terminal to log in" or "Pick folder", plus "Copy diagnostics".
- **Files:** `runtime/cli.rs`, `runtime/acp.rs`, `editor/sidebar.rs`, `editor/mod.rs`
- **Size:** M
- **Acceptance check:** With `codex` removed from PATH, the Codex chip shows "not installed" before any message is sent.

**19. Log search (Ctrl+F) and more filters** (agy A6, codex C10, claude K5)
- **Problem:** There are only two filters, All and ChatOnly. You can't find a keyword or see only the errors.
- **Change:** A search box with match highlights and next/previous, plus "Errors only" and "Agent-to-agent messages" filter chips.
- **Files:** `editor/activity.rs`, `editor/mod.rs`
- **Size:** M
- **Acceptance check:** Ctrl+F "panic" jumps through matches, including entries loaded with "load more".

**20. Unread markers and OS notifications** (claude K8, agy A16)
- **Problem:** When a long task finishes or fails while you are on another node or graph, or the window is in the background, nothing tells you.
- **Change:**
  - An unread dot on nodes and graphs that got a reply to the user or an error.
  - An optional OS notification or taskbar flash when the window isn't focused.
- **Files:** `editor/canvas.rs`, `editor/nav.rs`, `editor/mod.rs`
- **Size:** M
- **Acceptance check:** A reply arriving on an unselected node shows a dot, which clears when the node is opened.

**21. A command palette (Ctrl+K)** (codex C14, agy A14, claude K7)
- **Problem:** In large graphs, finding a node or graph means hunting with the mouse.
- **Change:** A fuzzy search over nodes, groups and graphs, plus commands: add node, auto-layout, timeline, terminal, stop. F2 renames the selection.
- **Files:** `editor/mod.rs`, `editor/nav.rs`, `editor/canvas.rs`
- **Size:** M
- **Acceptance check:** Ctrl+K, type part of a node name, Enter: the node is selected and the chat input has focus.

**22. See and cancel queued requests** (codex C6, agy A9 and A15)
- **Problem:** Messages sent while an agent is busy wait in a FIFO inbox that the user can't see or change.
- **Change:** Above the composer, show the request being worked on plus the queued items with sender, time and a preview. Unstarted user requests can be cancelled; cancelling cleans up the request status and the parent's pending count. The order of child replies is never changed.
- **Files:** `runtime/types.rs`, `runtime/scheduler.rs`, `runtime/state.rs`, `editor/activity.rs`
- **Size:** M
- **Acceptance check:** Queue 2 messages, cancel the second: it never runs, and the timeline shows it as cancelled.

**23. Jump between timeline and log by request id, and search the timeline** (agy A9)
- **Problem:** The timeline's "활동 보기" opens the node's log at the bottom, not at the request. The `peer · req N` badges in the log can't be clicked.
- **Change:** Clicking a request badge jumps to that request in the timeline or in the other agent's log, with a highlight. Add a search box and agent filter chips to the timeline.
- **Files:** `editor/timeline.rs`, `editor/activity.rs`, `editor/mod.rs`
- **Size:** M
- **Acceptance check:** Clicking "req 42" in a log scrolls the timeline to #42, and back.

**24. A combined team activity tab for groups** (codex C15, agy A5)
- **Problem:** The group panel shows only the leader's log, so following the discussion means opening each member.
- **Change:** A "Team" tab that merges all members' messages in time order, with sender badges, member filter chips, a status summary per member and the leader's final answer pinned. Following codex: this is view-only, and changing group structure is a separate item that we left out.
- **Files:** `editor/sidebar.rs`, `editor/activity.rs`, `runtime/types.rs` (needs a global order key)
- **Size:** M
- **Acceptance check:** In a 3-member array group, `post_group` messages and replies from all members appear in order in one feed.

**25. Token and cost budgets per task** (agy A11, codex C13, claude K4)
- **Problem:** The only caps are on turns. `Usage` is not saved, so it goes back to zero after a restart. Costs a runtime doesn't report look like $0.
- **Change:**
  - Optional `max_tokens` / `max_cost_usd` per user task.
  - These are checked before each new turn starts. Following codex: no claim of a hard live dollar cap during a turn.
  - A warning banner at 80%.
  - Save `Usage` with the project.
  - Show "not reported" instead of $0.
- **Files:** `model.rs`, `runtime/scheduler.rs`, `runtime/mod.rs`, `runtime/types.rs`, `editor/sidebar.rs`
- **Size:** M
- **Acceptance check:** With a 50k-token cap, no new turn starts after the cap is passed and the requester gets a clear `system_error`. Usage survives a restart.

**26. Starter templates and reusable presets** (agy A13, claude K12)
- **Problem:** New users start from an empty canvas. Good node setups and graphs can't be reused, except by exporting and importing JSON.
- **Change:**
  - Starter templates: leader + 2 workers, a 3-member discussion array, and a research → implement → review pipeline.
  - "Save node as preset" (prompt, runtime, model, permissions).
  - "Duplicate graph (structure only)" in the navigator.
  - A collapsible intro card in the overview.
- **Files:** `model.rs`, `editor/nav.rs`, `editor/sidebar.rs`, `editor/canvas.rs`
- **Size:** M
- **Acceptance check:** Creating from the "3-member discussion" template gives a working group, and a saved preset shows up when adding a node.

**27. Undo and redo in text fields** (agy A15)
- **Problem:** `TextInput` has no undo, so deleting part of a long system prompt by mistake can't be undone.
- **Change:** Ctrl+Z and Ctrl+Shift+Z/Ctrl+Y in `TextInput`, with an edit history that groups consecutive typing.
- **Files:** `text_input.rs`
- **Size:** S–M
- **Acceptance check:** Select all in the prompt field, delete, Ctrl+Z: the text is restored.

**28. Undo for graph edits, starting with deletes** (claude K1, agy A1, codex C5)
- **Problem:** Deleting nodes, edges or groups can't be undone, and deleting a node removes its `NodeState` (session, log, usage) right away.
- **Change:**
  - Phase 1 (M): delete becomes a soft delete with a tombstone, so "Undo delete" brings back the node, its edges, session and log. Layout moves and edge changes get Ctrl+Z.
  - Phase 2 (graph trash, full history) is deferred.
  - Undo never restarts a process.
- **Files:** `editor/mod.rs`, `editor/canvas.rs`, `model.rs`, `runtime/mod.rs`
- **Size:** M (phase 1)
- **Acceptance check:** Delete a node with a session, Ctrl+Z: the node, its edges and log are back, and its next turn resumes the same session.
- **Disagreement:** agy and codex rate full undo as L because of how `graph_rev` merges agent-made nodes. That's why it is ranked after #4 (confirmations) and cut down to phase 1.

**29. Stream agy replies live** (agy A8b)
- **Problem:** `acp.rs` holds back message and thought chunks until the next tool call or the end of the turn, so long Antigravity answers look frozen.
- **Change:** A separate live buffer for the text being streamed, flushed about every 300 ms or per paragraph, shown as one updating bubble rather than new log entries.
- **Files:** `runtime/acp.rs`, `runtime/types.rs`, `editor/activity.rs`
- **Size:** M
- **Acceptance check:** A 2-minute agy answer shows text growing in the log while it runs, and ends up as one log entry.

**30. Approval prompts in the app for risky tool calls, phase 1 for agy and Claude** (agy A10, claude K3, codex C12)
- **Problem:** Today the permission is all or nothing. Claude uses `acceptEdits`, Codex runs with `approval_policy=never`, and the ACP connection approves everything when shell is on. `needs-approval` is in the spec but not built.
- **Change:**
  - A third permission level, "ask for risky actions".
  - A `Status::NeedsApproval` state and a pending-approval queue, fed by ACP `session/request_permission` and Claude `--permission-prompt-tool`.
  - An approval card showing the tool, arguments and path, with [Allow once] [Allow this session] [Deny], plus an amber badge on the node.
  - Codex stays two-level, and the UI says so.
- **Files:** `model.rs`, `runtime/types.rs`, `runtime/acp.rs`, `runtime/cli.rs`, `mcp.rs`, `editor/*`
- **Size:** L
- **Acceptance check:** A Claude node in "ask" mode that tries to run Bash pauses until the user clicks Allow or Deny. Deny reaches the agent as a refusal.
- **Disagreement:** agy calls this L–XL because the runtimes differ so much and wanted it as a separate milestone. It stays on the list because it is the only safety gap that is in the spec and on the roadmap. #8 covers the part about when settings take effect first.

---

### Discussed and left out
- **Canvas zoom (A3/C9):** agy and codex agree it is L, since GPUI needs every coordinate, font size and hit area scaled by hand. The palette (#21) and auto-layout cover most of the need.
- **Full virtualization of the activity list (C11):** variable-height cards make it risky. #10, #16 and #14 deliver most of the benefit.
- **Per-turn git diff of the workdir (my K10):** I dropped it. agy pointed out that it would credit one agent with another agent's or the user's edits in a shared workdir, and it doesn't work outside git. It should come back together with worktree isolation.
- **Multi-select align tools, adopting or detaching group members, switching array↔vector, graph trash:** low value per effort for now. Codex asked to keep group-structure changes out of #24.

**Suggested first sprint:** #1–#9 and #14. They fix lost input, deletion by accident, hidden errors and UI stutter.
