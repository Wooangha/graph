//! Every key binding of the editor window in one table (E2): `bind_keys` registers it, the
//! terminal's mask is made from it and the palette's shortcut sheet lists it. Keys use
//! `secondary-` (Cmd on macOS, Ctrl elsewhere); GPUI's `cmd-` would be the Win key on Windows.

use gpui::{App, KeyBinding};

use crate::text_input::{SubmitSecondary, key_binding};

use super::{
    CancelRename, ClearSelection, ClosePalette, CopySelected, DeleteSelected, DuplicateSelected, FindInLog, FitView,
    NewProject, NudgeDown, NudgeLeft, NudgeRight, NudgeUp, OpenPalette, OpenProject, PaletteDown, PaletteUp, PasteClip,
    Redo, RenameSelected, SaveProject, SaveProjectAs, SelectAllNodes, ShowShortcuts, StopAll, ToggleInbox, ToggleNav,
    ToggleTerminal, Undo, ZoomIn, ZoomOut,
};

/// One GPUI binding: keystroke, key context, and the binding itself.
pub struct Binding {
    pub key: &'static str,
    pub context: Option<&'static str>,
    make: fn(&'static str, Option<&'static str>, &App) -> KeyBinding,
}

/// A line of the shortcut sheet and the bindings behind it.
pub struct Shortcut {
    pub desc: &'static str,
    pub bindings: &'static [Binding],
    /// The key also works inside the terminal. Otherwise the terminal keeps it for itself.
    pub in_terminal: bool,
}

macro_rules! bind {
    ($key:literal, $action:expr, $context:expr) => {
        Binding { key: $key, context: $context, make: |k, c, cx| key_binding(k, $action, c, cx) }
    };
}

/// The terminal toggle as its button shows it: the first of its keys below.
pub const TERMINAL_KEY: &str = if cfg!(target_os = "macos") { "ctrl-`" } else { "secondary-`" };

const CANVAS: Option<&str> = Some("GraphCanvas");

pub const SHORTCUTS: &[Shortcut] = &[
    Shortcut { desc: "저장", bindings: &[bind!("secondary-s", SaveProject, None)], in_terminal: false },
    Shortcut {
        desc: "다른 이름으로 저장",
        bindings: &[bind!("secondary-shift-s", SaveProjectAs, None)],
        in_terminal: false,
    },
    Shortcut {
        desc: "프로젝트 파일 열기", bindings: &[bind!("secondary-o", OpenProject, None)], in_terminal: false
    },
    Shortcut { desc: "새 그래프", bindings: &[bind!("secondary-n", NewProject, None)], in_terminal: false },
    Shortcut {
        desc: "명령 팔레트 (에이전트·그룹·그래프 찾기)",
        bindings: &[bind!("secondary-k", OpenPalette, None)],
        in_terminal: false,
    },
    Shortcut {
        desc: "활동 로그 / 타임라인 검색",
        bindings: &[bind!("secondary-f", FindInLog, None)],
        in_terminal: false,
    },
    Shortcut {
        desc: "선택한 에이전트·그룹(없으면 그래프) 이름 바꾸기",
        bindings: &[bind!("f2", RenameSelected, None)],
        in_terminal: false,
    },
    Shortcut {
        desc: "모든 에이전트 멈춤", bindings: &[bind!("secondary-.", StopAll, None)], in_terminal: false
    },
    Shortcut {
        desc: "터미널 열기/닫기",
        bindings: &[
            // Cmd+` is the system's "next window" on macOS and may not reach the app.
            #[cfg(target_os = "macos")]
            bind!("ctrl-`", ToggleTerminal, None),
            bind!("secondary-`", ToggleTerminal, None),
        ],
        in_terminal: true,
    },
    Shortcut {
        desc: "그래프 목록 열기/닫기", bindings: &[bind!("secondary-b", ToggleNav, None)], in_terminal: false
    },
    Shortcut {
        desc: "수신함 열기/닫기", bindings: &[bind!("secondary-i", ToggleInbox, None)], in_terminal: false
    },
    Shortcut { desc: "화면에 맞추기", bindings: &[bind!("secondary-0", FitView, None)], in_terminal: false },
    Shortcut {
        desc: if cfg!(target_os = "macos") {
            "캔버스 확대 / 축소 (Cmd+휠, 터치패드 핀치도 가능)"
        } else {
            "캔버스 확대 / 축소 (Ctrl+휠, 터치패드 핀치도 가능)"
        },
        bindings: &[bind!("secondary-=", ZoomIn, None), bind!("secondary--", ZoomOut, None)],
        in_terminal: false,
    },
    Shortcut {
        desc: "모두 선택 (캔버스, Shift+클릭으로 하나씩)",
        bindings: &[bind!("secondary-a", SelectAllNodes, CANVAS)],
        in_terminal: false,
    },
    Shortcut {
        desc: "선택한 에이전트·그룹 복사 / 붙여넣기 (캔버스)",
        bindings: &[bind!("secondary-c", CopySelected, CANVAS), bind!("secondary-v", PasteClip, CANVAS)],
        in_terminal: false,
    },
    Shortcut {
        desc: "선택한 에이전트·그룹 복제 (캔버스)",
        bindings: &[bind!("secondary-d", DuplicateSelected, CANVAS)],
        in_terminal: false,
    },
    Shortcut {
        desc: "선택한 에이전트·그룹 옮기기 (캔버스)",
        bindings: &[
            bind!("left", NudgeLeft, CANVAS),
            bind!("right", NudgeRight, CANVAS),
            bind!("up", NudgeUp, CANVAS),
            bind!("down", NudgeDown, CANVAS),
        ],
        in_terminal: false,
    },
    Shortcut {
        desc: "캔버스 편집 되돌리기 (정렬·이동·추가·연결·복제·붙여넣기·삭제)",
        bindings: &[bind!("secondary-z", Undo, CANVAS)],
        in_terminal: false,
    },
    Shortcut {
        desc: "캔버스 편집 다시 실행",
        bindings: &[bind!("secondary-shift-z", Redo, CANVAS), bind!("secondary-y", Redo, CANVAS)],
        in_terminal: false,
    },
    Shortcut {
        desc: "선택 삭제 (확인 후, 캔버스)",
        bindings: &[bind!("delete", DeleteSelected, CANVAS), bind!("backspace", DeleteSelected, CANVAS)],
        in_terminal: false,
    },
    Shortcut {
        desc: "선택 해제 · 이름 변경/팔레트 닫기",
        bindings: &[
            bind!("escape", ClearSelection, CANVAS),
            bind!("escape", CancelRename, Some("GraphRename")),
            bind!("escape", ClosePalette, Some("Palette")),
        ],
        in_terminal: false,
    },
    Shortcut {
        desc: "터미널 입력 기록 / 팔레트 항목 이동",
        bindings: &[
            bind!("up", PaletteUp, Some("Palette > TextInput")),
            bind!("down", PaletteDown, Some("Palette > TextInput")),
        ],
        in_terminal: false,
    },
    Shortcut {
        desc: "일하는 에이전트에게 지금 전하기 (메시지 입력창)",
        bindings: &[bind!("secondary-enter", SubmitSecondary, Some("TextInput"))],
        in_terminal: false,
    },
    Shortcut {
        desc: "이 단축키 목록",
        bindings: &[bind!("shift-/", ShowShortcuts, CANVAS), bind!("f1", ShowShortcuts, None)],
        in_terminal: false,
    },
    #[cfg(target_os = "macos")]
    Shortcut { desc: "앱 숨기기", bindings: &[bind!("secondary-h", super::HideApp, None)], in_terminal: true },
    #[cfg(target_os = "macos")]
    Shortcut {
        desc: "앱 종료 (에이전트는 백엔드에서 계속 돌아요)",
        bindings: &[bind!("secondary-q", super::Quit, None)],
        in_terminal: true,
    },
];

/// The distinct keys of a line, in table order.
pub fn keys(s: &Shortcut) -> Vec<&'static str> {
    let mut out: Vec<&'static str> = Vec::new();
    for b in s.bindings {
        if !out.contains(&b.key) {
            out.push(b.key);
        }
    }
    out
}

/// Keys the terminal gets itself instead of the app shortcut (bound to `NoAction` there).
pub fn terminal_mask() -> Vec<&'static str> {
    let mut out: Vec<&'static str> = Vec::new();
    for s in SHORTCUTS.iter().filter(|s| !s.in_terminal) {
        for k in keys(s) {
            if !out.contains(&k) {
                out.push(k);
            }
        }
    }
    out
}

/// Registers the table, then the terminal mask. Called after `text_input::bind_keys`, so the
/// palette's ↑/↓ win over plain cursor movement.
pub fn bind_keys(cx: &mut App) {
    let mut all: Vec<KeyBinding> =
        SHORTCUTS.iter().flat_map(|s| s.bindings.iter()).map(|b| (b.make)(b.key, b.context, cx)).collect();
    all.extend(terminal_mask().into_iter().map(|k| key_binding(k, gpui::NoAction, Some("Terminal"), cx)));
    cx.bind_keys(all);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_platform_neutral() {
        for s in SHORTCUTS {
            for b in s.bindings {
                if b.key == TERMINAL_KEY {
                    continue; // Cmd+` belongs to macOS
                }
                assert!(!b.key.starts_with("ctrl-") && !b.key.starts_with("cmd-"), "{} should use secondary-", b.key);
            }
        }
    }

    #[test]
    fn every_key_parses_on_every_platform() {
        // Parsed when the app starts: a bad key would stop it there.
        use gpui::{Keystroke, OperatingSystem};
        let all = SHORTCUTS.iter().flat_map(|s| s.bindings).map(|b| b.key).chain([TERMINAL_KEY]);
        for k in all {
            for os in [OperatingSystem::Mac, OperatingSystem::Windows, OperatingSystem::Linux] {
                for stroke in k.split_whitespace() {
                    assert!(Keystroke::parse_with_os(stroke, os).is_ok(), "{k} on {os:?}");
                }
            }
        }
    }

    #[test]
    fn terminal_keeps_every_app_key_but_the_ones_marked_for_it() {
        let mask = terminal_mask();
        assert!(!mask.contains(&"secondary-`"));
        for k in ["secondary-d", "secondary-z", "escape", "up", "down", "delete", "f1", "secondary-k"] {
            assert!(mask.contains(&k), "{k} is missing from the terminal mask");
        }
        // ↑/↓ are on two lines: the canvas and the palette.
        let all: std::collections::HashSet<&str> = SHORTCUTS.iter().flat_map(keys).collect();
        let shared = SHORTCUTS.iter().filter(|s| s.in_terminal).flat_map(keys).count();
        assert_eq!(mask.len(), all.len() - shared, "every key once, minus the terminal toggle and the app menu");
    }

    #[test]
    fn keys_a_text_field_uses_are_never_bound_window_wide() {
        // A text field's own bindings win only over ones without a narrower context.
        let text_keys =
            ["secondary-a", "secondary-c", "secondary-v", "secondary-x", "secondary-z", "secondary-shift-z"];
        let text_keys = text_keys.into_iter().chain(["secondary-y", "left", "right", "up", "down", "delete"]);
        // The composer's second sending key is the text field's own.
        let own = SHORTCUTS.iter().flat_map(|s| s.bindings).filter(|b| b.key == "secondary-enter");
        assert_eq!(own.map(|b| b.context).collect::<Vec<_>>(), [Some("TextInput")]);
        for k in text_keys.chain(["backspace", "home", "end", "enter"]) {
            for b in SHORTCUTS.iter().flat_map(|s| s.bindings).filter(|b| b.key == k) {
                assert!(matches!(b.context, Some("GraphCanvas" | "Palette > TextInput")), "{k} in {:?}", b.context);
            }
        }
    }

    #[test]
    fn no_binding_is_registered_outside_the_table() {
        for (name, src) in [("mod.rs", include_str!("mod.rs")), ("palette.rs", include_str!("palette.rs"))] {
            for call in ["KeyBinding::new(", "key_binding("] {
                assert!(!src.contains(call), "{name} registers a key outside shortcuts.rs");
            }
        }
    }
}
