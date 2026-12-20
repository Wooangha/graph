//! What the agent settings and the CLI card say about the permission limits a CLI applies
//! (`docs/security-gaps-spec.md` 5). Pure, so the tests stand in for looking at the screen.
#![cfg_attr(not(feature = "gui"), allow(dead_code))]

use super::health::{GuardState, Guards};
use crate::model::Runtime;

/// The web toggle's tooltip as it has always been.
pub const WEB_EXPLAIN: &str = "켜면 웹을 검색하고 페이지를 가져올 수 있어요. 끄면 웹에 접근하지 않아요.";
/// The tooltip for a Claude or Antigravity agent that may run commands: its commands still go online.
pub const WEB_EXPLAIN_SHELL: &str = "웹 검색·가져오기 도구를 막아요. 명령으로 하는 접속(curl 등)은 막지 못해요";
/// The tooltip for a Codex agent that may run commands, on a Codex that takes the web settings:
/// the web switch opens and closes its commands' network too.
pub const WEB_EXPLAIN_CODEX_SHELL: &str =
    "켜면 웹을 검색하고 페이지를 가져오고, 명령(curl 등)으로도 인터넷에 접속할 수 있어요. 끄면 둘 다 막아요.";
pub const STORE_WARN: &str =
    "⚠ 이 Codex 버전은 읽기 전용이어도 앱 저장소 폴더(토큰 포함)를 읽을 수 있어요 · Codex를 업데이트해 주세요";
pub const WEB_WARN: &str = "⚠ 이 Codex 버전에서는 웹 끄기가 적용되지 않아요 · Codex를 업데이트해 주세요";
pub const APPS_WARN: &str = "⚠ 이 Codex 버전에서는 연결 앱(Gmail·GitHub 등)을 끄지 못해요 · Codex를 업데이트해 주세요";

/// What the permission toggles of one agent say.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notes {
    /// Under the edits-and-commands toggle while it is off.
    pub shell_warn: Option<&'static str>,
    /// Under the web toggle, in this order.
    pub web_warn: Vec<&'static str>,
    /// The web toggle's tooltip.
    pub web_explain: &'static str,
}

/// The notes for an agent on `runtime` with these permissions, given what its backend found out
/// (`None`: an older backend, or a CLI that isn't checked). Only `Unsupported` warns: what wasn't
/// checked isn't called unsafe. `no_sandbox`: the agent's `샌드박스 없이 실행` switch (8).
pub fn permission_notes(
    runtime: Runtime,
    allow_shell: bool,
    allow_web: bool,
    no_sandbox: bool,
    guards: Option<&Guards>,
) -> Notes {
    // Codex without its sandbox: its commands are online whatever the web switch says, as
    // Claude's are.
    let unsandboxed = runtime == Runtime::CodexCli && allow_shell && no_sandbox;
    let unsupported = |pick: fn(&Guards) -> GuardState| {
        runtime == Runtime::CodexCli && guards.is_some_and(|g| pick(g) == GuardState::Unsupported)
    };
    let mut web_warn = Vec::new();
    if !allow_web && unsupported(|g| g.web_off) {
        web_warn.push(WEB_WARN);
    }
    if unsupported(|g| g.apps_off) {
        web_warn.push(APPS_WARN);
    }
    Notes {
        shell_warn: (!allow_shell && unsupported(|g| g.store_read)).then_some(STORE_WARN),
        web_warn,
        // Codex's sandbox follows the web switch for its commands once it takes the settings
        // (2.2); the others' commands are never kept offline.
        web_explain: match runtime {
            Runtime::CodexCli if unsandboxed && !allow_web => WEB_EXPLAIN_SHELL,
            Runtime::CodexCli if unsandboxed => WEB_EXPLAIN,
            Runtime::CodexCli if allow_shell && guards.is_some_and(|g| g.net_on && g.web_off == GuardState::Ok) => {
                WEB_EXPLAIN_CODEX_SHELL
            }
            Runtime::ClaudeCli | Runtime::Agy if allow_shell && !allow_web => WEB_EXPLAIN_SHELL,
            _ => WEB_EXPLAIN,
        },
    }
}

/// How a line of the CLI card looks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    /// A warning (amber).
    Warn,
    /// A quiet note (faint).
    Faint,
}

pub const CARD_STORE_WARN: &str =
    "⚠ 이 버전은 읽기 전용 에이전트가 토큰이 든 앱 저장소 폴더를 읽는 것을 막지 못해요 · 업데이트해 주세요";
pub const CARD_WARN: &str = "⚠ 이 버전은 일부 권한 제한을 적용하지 못해요 · 업데이트해 주세요";
pub const CARD_CANNOT_CHECK: &str = "이 PC에서는 권한 제한이 적용되는지 확인하지 못했어요";
pub const CARD_CANNOT_CHECK_TIP: &str = "Codex의 점검 명령을 실행할 수 없었어요. 이 동안 읽기 전용 Codex 에이전트도 앱 저장소 폴더를 읽을 수 있고, 웹과 연결 앱이 꺼지지 않을 수 있어요";

/// The line under a CLI's row on the CLI card, with its tooltip, if there is one to show.
pub fn guard_card_line(guards: Option<&Guards>) -> Option<(Tone, &'static str, String)> {
    let g = guards?;
    let missing: Vec<&str> = [
        (g.store_read, "읽기 전용 에이전트의 저장소 폴더 읽기 막기"),
        (g.web_off, "웹 끄기"),
        (g.apps_off, "연결 앱(Gmail·GitHub 등) 끄기"),
    ]
    .into_iter()
    .filter(|(state, _)| *state == GuardState::Unsupported)
    .map(|(_, what)| what)
    .collect();
    if !missing.is_empty() {
        let text = if g.store_read == GuardState::Unsupported { CARD_STORE_WARN } else { CARD_WARN };
        return Some((Tone::Warn, text, format!("이 버전이 적용하지 못하는 것: {}", missing.join(" · "))));
    }
    g.cannot_check.then(|| (Tone::Faint, CARD_CANNOT_CHECK, CARD_CANNOT_CHECK_TIP.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use GuardState::{Ok, Unknown, Unsupported};

    fn guards(store_read: GuardState, web_off: GuardState, apps_off: GuardState) -> Guards {
        Guards { store_read, web_off, apps_off, cannot_check: false, net_on: true }
    }

    #[test]
    fn permission_notes_follow_the_table() {
        let (codex, claude, agy) = (Runtime::CodexCli, Runtime::ClaudeCli, Runtime::Agy);
        let none = guards(Unsupported, Unsupported, Unsupported);
        let fine = guards(Ok, Ok, Ok);
        let notes = |rt, shell, web, g: Option<&Guards>| permission_notes(rt, shell, web, false, g);

        // Codex with every limit unsupported, everything off: all three warnings.
        let n = notes(codex, false, false, Some(&none));
        assert_eq!(
            n,
            Notes { shell_warn: Some(STORE_WARN), web_warn: vec![WEB_WARN, APPS_WARN], web_explain: WEB_EXPLAIN }
        );
        // A permission that is on needs no limit: only the apps stay, with the web on or off.
        let n = notes(codex, true, true, Some(&none));
        assert_eq!((n.shell_warn, n.web_warn), (None, vec![APPS_WARN]));
        // One group at a time.
        assert_eq!(notes(codex, false, true, Some(&guards(Unsupported, Ok, Ok))).shell_warn, Some(STORE_WARN));
        assert_eq!(notes(codex, true, false, Some(&guards(Ok, Unsupported, Ok))).web_warn, vec![WEB_WARN]);
        assert_eq!(notes(codex, true, true, Some(&guards(Ok, Ok, Unsupported))).web_warn, vec![APPS_WARN]);
        // Normal, not yet known, an older backend: nothing.
        for g in [Some(&fine), Some(&guards(Unknown, Unknown, Unknown)), None] {
            let n = notes(codex, false, false, g);
            assert_eq!(n, Notes { shell_warn: None, web_warn: vec![], web_explain: WEB_EXPLAIN });
        }
        let cannot = Guards { cannot_check: true, ..guards(Unknown, Unknown, Unknown) };
        assert_eq!(notes(codex, false, false, Some(&cannot)).web_warn, Vec::<&str>::new());
        // Codex with commands: the web switch is its commands' network too, once it takes the
        // settings; read-only, or not known to take them, the usual tooltip.
        for web in [true, false] {
            assert_eq!(notes(codex, true, web, Some(&fine)).web_explain, WEB_EXPLAIN_CODEX_SHELL);
            assert_eq!(notes(codex, false, web, Some(&fine)).web_explain, WEB_EXPLAIN);
            // An older backend that checks but doesn't open the commands' network.
            let older = Guards { net_on: false, ..fine };
            for g in [Some(&none), Some(&guards(Ok, Unknown, Ok)), Some(&older), None] {
                assert_eq!(notes(codex, true, web, g).web_explain, WEB_EXPLAIN, "{g:?}");
            }
        }
        // Claude and Antigravity never warn, and with commands on and the web off say what's left.
        for rt in [claude, agy] {
            for (shell, web) in [(true, true), (true, false), (false, true), (false, false)] {
                let n = notes(rt, shell, web, Some(&none));
                assert_eq!((n.shell_warn, n.web_warn.len()), (None, 0), "{rt:?}");
                let want = if shell && !web { WEB_EXPLAIN_SHELL } else { WEB_EXPLAIN };
                assert_eq!(n.web_explain, want, "{rt:?} shell={shell} web={web}");
            }
        }
    }

    /// Security-gaps spec 8: a Codex agent run without its sandbox (commands on) has its commands
    /// online whatever the web switch says, as Claude's are; read-only, the switch does nothing.
    #[test]
    fn without_the_sandbox_codex_says_what_claude_says() {
        let (codex, claude, agy) = (Runtime::CodexCli, Runtime::ClaudeCli, Runtime::Agy);
        let fine = guards(Ok, Ok, Ok);
        let none = guards(Unsupported, Unsupported, Unsupported);
        for g in [Some(&fine), Some(&none), None] {
            assert_eq!(permission_notes(codex, true, false, true, g).web_explain, WEB_EXPLAIN_SHELL, "{g:?}");
            assert_eq!(permission_notes(codex, true, true, true, g).web_explain, WEB_EXPLAIN, "{g:?}");
            for web in [true, false] {
                // Read-only: as without the switch.
                assert_eq!(
                    permission_notes(codex, false, web, true, g),
                    permission_notes(codex, false, web, false, g),
                    "{g:?}"
                );
                for rt in [claude, agy] {
                    for shell in [true, false] {
                        assert_eq!(
                            permission_notes(rt, shell, web, true, g),
                            permission_notes(rt, shell, web, false, g),
                            "{rt:?}"
                        );
                    }
                }
            }
        }
        // The warnings stay: Codex's own web search and the apps still rely on its settings.
        let n = permission_notes(codex, true, false, true, Some(&none));
        assert_eq!(n.web_warn, vec![WEB_WARN, APPS_WARN]);
    }

    #[test]
    fn the_cli_card_warns_about_the_token_first_and_lists_everything_missing() {
        let line = |g: Guards| guard_card_line(Some(&g));
        let (tone, text, tip) = line(guards(Unsupported, Unsupported, Unsupported)).unwrap();
        assert_eq!((tone, text), (Tone::Warn, CARD_STORE_WARN));
        for what in ["읽기 전용 에이전트의 저장소 폴더 읽기 막기", "웹 끄기", "연결 앱(Gmail·GitHub 등) 끄기"]
        {
            assert!(tip.contains(what), "{tip}");
        }
        assert_eq!(line(guards(Unsupported, Ok, Ok)).unwrap().1, CARD_STORE_WARN);
        let (tone, text, tip) = line(guards(Ok, Unsupported, Unknown)).unwrap();
        assert_eq!((tone, text), (Tone::Warn, CARD_WARN));
        assert!(tip.contains("웹 끄기") && !tip.contains("연결 앱") && !tip.contains("저장소"), "{tip}");
        assert_eq!(line(guards(Ok, Ok, Unsupported)).unwrap().1, CARD_WARN);
        // A machine that can't run the checks says so, quietly.
        let cannot = Guards { cannot_check: true, ..guards(Unknown, Unknown, Unknown) };
        assert_eq!(line(cannot), Some((Tone::Faint, CARD_CANNOT_CHECK, CARD_CANNOT_CHECK_TIP.to_string())));
        // Nothing to say when all is well, still unknown, or from an older backend.
        assert_eq!(line(guards(Ok, Ok, Ok)), None);
        assert_eq!(line(guards(Unknown, Unknown, Unknown)), None);
        assert_eq!(guard_card_line(None), None);
    }

    #[test]
    fn an_older_report_reads_without_guards_and_unknown_states_are_unknown() {
        let old = r#"{"runtime":"CodexCli","path":null,"version":"1","status":"available",
            "failure_kind":null,"hint":null,"diagnostic":null}"#;
        let h: super::super::health::RuntimeHealth = serde_json::from_str(old).unwrap();
        assert!(h.guards.is_none());
        let newer: Guards = serde_json::from_str(r#"{"store_read":"ok","web_off":"something-new"}"#).unwrap();
        assert_eq!(
            newer,
            Guards { store_read: Ok, web_off: Unknown, apps_off: Unknown, cannot_check: false, net_on: false },
            "an older backend's: its commands stay offline"
        );
        let g = guards(Ok, Unsupported, Unknown);
        assert_eq!(serde_json::from_str::<Guards>(&serde_json::to_string(&g).unwrap()).unwrap(), g);
    }
}
