# Getting started

This guide takes you from the download to two agents working together. The app's UI is in Korean, so labels are given as they appear, with the English in brackets. The [README](../README.md) has the full reference, a [glossary](../README.md#glossary-korean-ui-labels) and [troubleshooting](../README.md#troubleshooting).

## 1. Install

1. Download [ai-graph-desktop-windows-x86_64.zip](https://github.com/Wooangha/graph/releases/latest/download/ai-graph-desktop-windows-x86_64.zip) and extract it to a folder that you keep, for example `C:\Tools\ai-graph`.
2. Install at least one agent CLI and log in to it once in a terminal. Claude and Codex are npm packages, so they need [Node.js](https://nodejs.org/).

   ```powershell
   npm install -g @anthropic-ai/claude-code
   claude
   ```

   ```powershell
   npm install -g @openai/codex
   codex login
   ```

   Antigravity comes from [antigravity.google](https://antigravity.google/).
3. Run `ai-graph.exe`. The download is not signed, so Windows may ask you to confirm the first start.

On another system, or to change the code, [build it from source](../README.md#build-from-source).

## 2. First run

A PC without a graph shows a setup screen with three steps:

1. **작업 폴더** (work folder): pick the project that the agents should work on. Agents can edit files and run commands there by default, so for a first try choose a folder under version control or a copy.
2. **CLI 확인** (CLI check): each CLI is shown with its state. If one is missing, copy its install command, run it, and press **↻ 다시 점검** (check again).
3. **시작하기** (start): pick a template or a single agent. For this guide, pick a single agent, for example **Claude 에이전트**.

## 3. Talk to one agent

1. Click the agent's card on the canvas. The panel on the right opens on **활동** (activity).
2. Type a request, for example "이 폴더가 어떤 프로젝트인지 요약해 줘" (summarize what this project is), and press `Enter`. `Shift+Enter` adds a line.
3. Watch the steps appear: tool calls, their results, then the answer. The card shows **▶ 실행 중** (running) meanwhile.

To stop the agent, press **■** in the panel. `Ctrl+.` stops every agent.

Its **설정** (settings) tab holds the name, role, instructions, model and permissions. Turn off **파일 수정 · 명령 실행** (edit files, run commands) to make the agent read-only.

## 4. Add a second agent and connect it

1. Drag from the dot on the right edge of the first card to an empty spot and let go. A small picker opens.
2. Pick a CLI. The new agent appears there, already connected with an arrow.
3. In its **설정** tab, give it a short name such as `reviewer` and a role such as "코드를 읽고 문제를 찾아요" (reads code and finds problems). Other agents see the role when they decide whom to ask.

The arrow's direction matters: the first agent can send requests to `reviewer`, and `reviewer` can only answer.

Now ask the first agent something that needs both, for example "README를 고칠 점을 정리하고 reviewer에게 검토를 받아 줘" (list what to improve in the README and have `reviewer` check it). The first agent sends a request and ends its turn (**… 응답 대기**, waiting), the second one works and replies, and the reply wakes the first one to finish.

To see who asked whom, how long it took and what it cost, click an empty spot on the canvas and open the **타임라인** (timeline) tab.

## 5. Find your way around

| To do this | Use |
|---|---|
| Add an agent | **+ 추가** in the toolbar, or double-click empty canvas |
| Move around | Right-drag or wheel to pan, `Ctrl`+wheel to zoom, `Ctrl+0` to see everything |
| Select several | Drag a box, or `Shift`+click |
| Copy agents, also to another graph | `Ctrl+C`, `Ctrl+V` |
| Undo a canvas edit | `Ctrl+Z` |
| Find an agent, graph or command | `Ctrl+K` |
| See every shortcut | `?` or `F1` |

## 6. Keep costs in check

Each request starts turns, and agents can start turns in one another. In **개요 → 설정** (overview → settings):

- **전체 턴** (total turns) caps how many turns one message of yours may lead to in the whole graph.
- **한도와 예산** (limits and budget) has token and cost budgets. At 100 % no new turns start.
- **개요 → 사용량** (usage) shows what each agent used, and what is left of your CLI accounts' limits.

## 7. Close the window, or stop for real

Closing the window leaves the agents running in the backend; open the app again to see how far they got. To stop everything, use **백엔드 종료** (stop the backend) in the overview, or run `.\ai-graph.exe stop` in the app's folder. Unfinished work is saved, and the next start offers **이어서 진행** (continue).

## Next steps

- **Groups:** **+ 추가 → Array 그룹** makes a team with a leader (★) that acts as one node.
- **Agents that create agents:** turn on **에이전트 만들기** (create agents) for an agent.
- **Another PC:** **+** at the top of the workspace sidebar → **SSH 머신 추가** (add an SSH machine) connects to another machine's backend. See [Remote control](../README.md#remote-control-ssh).
