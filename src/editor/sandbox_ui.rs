//! The `샌드박스 없이 실행` switch of a Codex agent (`docs/security-gaps-spec.md` 8): shown for
//! Codex on a backend that knows it, faint while the agent may not run commands, and an amber
//! line while it is on and in effect. The look is a pure function, so tests stand in for the screen.

use gpui::{ClickEvent, Context, Stateful, prelude::*};

use super::GraphEditor;
use super::components::toggle_line_dimmed;
use crate::model::{AgentNode, Runtime};

pub(super) const NO_SANDBOX_TITLE: &str = "샌드박스 없이 실행";
pub(super) const NO_SANDBOX_EXPLAIN: &str =
    "GPU, 네트워크, 작업 폴더 밖 파일까지 이 PC 사용자 권한으로 써요. 믿는 작업에만 켜요.";
/// Why it is faint: without commands Codex stays read-only, and the switch does nothing.
pub(super) const NO_SANDBOX_NEEDS_SHELL: &str = "파일 수정 · 명령 실행을 켜야 적용돼요";
/// The amber line while it is on and in effect.
pub(super) const NO_SANDBOX_ON: &str = "⚠ 샌드박스 없이 실행 중 · 명령이 이 PC의 모든 파일과 네트워크에 닿아요";

/// How the switch looks; `None`: not shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct SandboxLook {
    pub dimmed: Option<&'static str>,
    pub warn: Option<&'static str>,
}

/// `backend_knows`: the backend runs Codex by the switch (an older one, even on this PC, drops it).
pub(super) fn no_sandbox_look(node: &AgentNode, backend_knows: bool) -> Option<SandboxLook> {
    if node.runtime != Runtime::CodexCli || !backend_knows {
        return None;
    }
    if !node.allow_shell {
        return Some(SandboxLook { dimmed: Some(NO_SANDBOX_NEEDS_SHELL), warn: None });
    }
    Some(SandboxLook { dimmed: None, warn: node.runs_without_sandbox().then_some(NO_SANDBOX_ON) })
}

impl GraphEditor {
    /// The switch under the other permissions, for a Codex agent. Mouse only, as every settings switch.
    pub(super) fn no_sandbox_switch(&self, node: &AgentNode, cx: &mut Context<Self>) -> Option<Stateful<gpui::Div>> {
        let look = no_sandbox_look(node, self.runtime.backend_has_no_sandbox())?;
        let line = toggle_line_dimmed(
            "perm-no-sandbox",
            NO_SANDBOX_TITLE,
            NO_SANDBOX_EXPLAIN,
            look.warn,
            node.no_sandbox,
            look.dimmed,
        );
        if look.dimmed.is_some() {
            return Some(line);
        }
        let id = node.id;
        Some(line.on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
            if let Some(n) = this.graph.node_mut(id) {
                n.no_sandbox = !n.no_sandbox;
            }
            this.sync();
            cx.notify();
        })))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agent(runtime: Runtime, shell: bool, on: bool) -> AgentNode {
        AgentNode { runtime, allow_shell: shell, no_sandbox: on, ..AgentNode::default() }
    }

    #[test]
    fn the_switch_shows_for_codex_on_a_backend_that_knows_it_faint_without_commands() {
        let shown = |a: &AgentNode| SandboxLook { dimmed: None, warn: a.no_sandbox.then_some(NO_SANDBOX_ON) };
        for on in [false, true] {
            let codex = agent(Runtime::CodexCli, true, on);
            assert_eq!(no_sandbox_look(&codex, true), Some(shown(&codex)), "on={on}");
            // Read-only: faint, and no amber line even when it is on (it does nothing).
            let read_only = agent(Runtime::CodexCli, false, on);
            assert_eq!(
                no_sandbox_look(&read_only, true),
                Some(SandboxLook { dimmed: Some(NO_SANDBOX_NEEDS_SHELL), warn: None })
            );
            // An older backend would drop it: hidden.
            assert_eq!(no_sandbox_look(&codex, false), None);
            // Claude and Antigravity have no such sandbox switch.
            for rt in [Runtime::ClaudeCli, Runtime::Agy] {
                assert_eq!(no_sandbox_look(&agent(rt, true, on), true), None, "{rt:?}");
            }
        }
    }
}
