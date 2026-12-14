# GUI simplification + typing lag (decided)

> Decided by: claude-2 after a discussion with claude-3 through claude-7. User request: "There's too much information on screen" and "typing sometimes feels slow."

## Principles
1. **Only show what's out of the ordinary.** Idle, 0 and healthy values aren't shown; abnormal states (errors, disconnected, version mismatch, warnings) always are.
2. **Row actions show on hover or selection,** and every one is also reachable from a right-click/⋯ menu or a keyboard shortcut.
3. **Each piece of information appears in one place only.** Don't repeat the same state in multiple places.
4. **The answer body stands out; narration, tools and meta text are faint.** Errors are never collapsed.
5. Type scale (theme.rs): `FS_META=11 · FS_BODY_SM=12 · FS_BODY=13.5 · FS_TITLE=15`; nothing under 11px. ACCENT is only for the primary action, selection and the running state; status colors are only for status; the runtime color is only for the small dot.

## Never remove
Stop all (visible while running + Ctrl+.), the per-node ■ stop, status pills **with text**, the unread dot, the idle-timeout warning (at ≥75%), queue cancel, errors/retry/quota reset time, the req badge and timeline jump, Ctrl+F, the streaming draft, "N new ↓", the leader ★, ↳ parent (in the card tooltip; on the card only when no arrow from the parent is drawn), the SSH badge, abnormal machine states, delete confirmations, the visible state of permission toggles, image attachments.

## Owners and decisions (file ownership is exclusive; ask the owner before touching another owner's file)

### claude-5: performance (runtime/mirror.rs, editor/mod.rs render path)
- P6 (first): with `AI_GRAPH_PERF=1`, log `GraphEditor::render` time and frames over 16ms. Record before/after numbers.
- P1: in apply_mirror, deserialize outside the lock and swap fields only under the lock; skip no-op bumps.
- P5: trim the 1-second full re-render while running (only if it's cheap to do).
- Shares results with claude-6 (activity) and claude-4 (canvas) on what to cache. P4 (splitting into separate views) only if P1–P3 + C6 don't fix the lag.

### claude-6: activity panel (editor/activity.rs, markdown.rs)
- A1: one summary line per turn ("명령 3개 실행, README.md 편집 … · 1분 12초 ▸"); the last Assistant message is the body; narration is faint inline when expanded; the running turn shows only its last 3 steps; failures get a red marker; the turn-end cost line is folded into the summary line.
- A2: filter bar goes from 2 rows to a 🔍 + ⋯ menu (오류만, 에이전트 간 메시지만, 모두 펼치기, Markdown), with a single chip while a filter is active.
- A4 (= claude-7 C1): merge the run strip, the queue box and the composer's queue notice into **one strip**: "● 실행 중 1:53 · 대기 1 ▸" (expands to queue rows with cancel). Show idle time only at ≥75%. *Superseded for the queue rows by `docs/pending-messages-spec.md`: waiting messages move to the end of the log, and the strip keeps only their count.*
- A5: message card chrome: copy shows on hover, faint timestamp, keep the req badge.
- C2 (composer): show To: only when the recipient differs; the session ID moves to the header ⋯ menu; the bottom row is 📎 + send.
- P3: cache (items, stats) keyed by (graph, node, last seq, filter, limit, query); remove the per-frame `to_vec` deep copy.
- P2: virtualize the feed with `gpui::list` + ListState.

### claude-7: right panel header, settings tab, top bar, theme (editor/sidebar.rs, theme.rs, components.rs)
- C5: add the type-scale constants to theme.rs **first** and tell everyone (each owner applies them in their own files).
- A3/C3 node header in 2 rows: ① name · status · [■ while running] · ⋯ (new session, clear log, copy session ID) · × ② faint "턴 2/30 · 25.6M 토큰 · $137.11"; the gauge only at ≥80%.
- C4 settings tab: Basics / Permissions (one line per toggle, description in a tooltip, a one-line warning when on) / Advanced (collapsed) / Danger.
- Top bar T1–T4: remove "턴 N/400" (show as a warning chip only at ≥80%); merge running + stop into one segmented control ("● 1 실행 중 | ■ 정지"; when idle, a faint ■ icon); search and terminal become icon buttons with tooltips; the breadcrumb shows only the graph name (folder in a tooltip); the SSH badge shows ms only at ≥300ms.
- C6/C7: color rules and unified components (sm/md buttons, one chip style, `meta_text()`/`section_label()`).

### claude-3: left navigation (editor/nav.rs; the `row_actions` helper in components.rs is agreed with claude-7)
- S1–S3: row actions on hover (`group_hover`) + right-click menu; hide idle "N명"; workspace path in a tooltip; machine rows show the dot and name only when healthy, ms only at ≥300ms, abnormal states always.
- S4: with no remote machines, drop the "이 PC" level; collapse the section header into a single "+" menu.
- S5: investigate why "그래프 1" appears twice (store.rs) and fix it if it's a bug.

### claude-4: canvas (editor/canvas.rs, model.rs layout constants)
- C1/C2: card goes from 3 rows to 2; hide the idle pill; remove "역할 설명 없음"; remove the model chip footer (shown on hover/selection); remove "턴 N"; NODE_H ≈ 64.
- C3: group members as compact 32px rows (`MEMBER_H=32`, `MEMBER_GAP=4`, `Graph::node_h(n)` helper, repack on load).
- C4: group header shows name, kind icon and member count; turn info only at ≥80% or on hover.
- C5: the canvas hint only for empty/small graphs (otherwise a "?" icon); auto-layout/fit become icon buttons; ports are faint and brighten on hover/drag.
- C6 (performance): one runtime lock per frame → `HashMap<u64, CardSummary>`; no AgentNode clones; cache telemetry by log length.

## Workflow
- Everyone works in the same working tree, so **edit only your own files.** If you need to change someone else's file, ask that owner.
- When done: `cargo build`, `cargo test`, `cargo clippy --all-targets -- -D warnings` must pass → `git add <your files only>` → commit (**don't push**; claude-2 checks and pushes together). If the build breaks because of someone else's in-progress change, wait a moment and retry, or tell that owner.
- Each owner updates the README if UI wording or shortcuts change.
- antigravity-1 is not touching src/editor/* or text_input.rs.
