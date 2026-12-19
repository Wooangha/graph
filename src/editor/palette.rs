//! Keyboard help (`?`, F1) and the command palette (Ctrl+K): a modal over the whole window.
//! Both share one overlay; the palette fuzzy-searches agents, groups, graphs and commands.

use gpui::{
    AnyElement, ClickEvent, Context, Entity, FocusHandle, Focusable, FontWeight, MouseButton, Subscription, Window,
    div, prelude::*, px, relative, rgb,
};

use crate::model::Runtime;
use crate::text_input::{Changed, Submit, TextInput};

use super::components::{dot, ghost};
use super::theme::{ACCENT_SOFT, BG, BORDER, BORDER_STRONG, FAINT, MONO, PANEL, RAISED, TEXT, alpha};
use super::{
    ClosePalette, FitView, GraphEditor, OpenPalette, PaletteDown, PaletteUp, RenameSelected, SaveProject,
    ShowShortcuts, StopAll, Tab, ToggleTerminal,
};

use super::shortcuts::{self, SHORTCUTS};

/// The shortcut sheet: (keys as shown, what they do), one line per row of `SHORTCUTS`.
pub fn sheet_rows() -> Vec<(String, &'static str)> {
    SHORTCUTS
        .iter()
        .map(|s| (shortcuts::keys(s).iter().map(|k| pretty_key(k)).collect::<Vec<_>>().join(" / "), s.desc))
        .collect()
}

/// "secondary-shift-s" → "Ctrl+Shift+S" ("Cmd+Shift+S" on macOS).
pub fn pretty_key(k: &str) -> String {
    // In "secondary--" the last dash is the key itself.
    let (mods, minus) = k.strip_suffix("--").map_or((k, None), |m| (m, Some("-")));
    mods.split('-')
        .chain(minus)
        .filter(|p| !p.is_empty())
        .map(|p| match p {
            "secondary" if cfg!(target_os = "macos") => "Cmd".to_string(),
            "secondary" => "Ctrl".to_string(),
            "ctrl" => "Ctrl".to_string(),
            "shift" => "Shift".to_string(),
            "alt" => "Alt".to_string(),
            "cmd" => "Cmd".to_string(),
            "escape" => "Esc".to_string(),
            "backspace" => "Backspace".to_string(),
            "delete" => "Delete".to_string(),
            "up" => "↑".to_string(),
            "down" => "↓".to_string(),
            "left" => "←".to_string(),
            "right" => "→".to_string(),
            "/" => "/".to_string(),
            other if other.len() == 1 => other.to_uppercase(),
            other => {
                let mut c = other.chars();
                c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
            }
        })
        .collect::<Vec<_>>()
        .join("+")
}

/// Fuzzy match: every query character must appear in order (case-insensitive). Higher is better:
/// consecutive runs and word starts score more, long gaps cost.
pub fn fuzzy_score(query: &str, text: &str) -> Option<i32> {
    let q: Vec<char> = query.chars().filter(|c| !c.is_whitespace()).flat_map(char::to_lowercase).collect();
    if q.is_empty() {
        return Some(0);
    }
    let t: Vec<char> = text.chars().flat_map(char::to_lowercase).collect();
    let mut score = 0;
    let (mut qi, mut last): (usize, Option<usize>) = (0, None);
    for (ti, c) in t.iter().enumerate() {
        if qi < q.len() && *c == q[qi] {
            score += 10;
            match last {
                Some(l) if l + 1 == ti => score += 15,
                Some(l) => score -= (ti - l - 1).min(8) as i32,
                None => score -= ti.min(8) as i32,
            }
            if ti == 0 || !t[ti - 1].is_alphanumeric() {
                score += 8;
            }
            last = Some(ti);
            qi += 1;
        }
    }
    (qi == q.len()).then_some(score)
}

#[derive(Clone, Debug, PartialEq)]
pub enum Target {
    Node(u64),
    Group(u64),
    Graph(String),
    AddAgent(Runtime),
    AutoLayout,
    Timeline,
    Terminal,
    StopAll,
    FitView,
    Save,
    Shortcuts,
    /// New graph from a starter template (index into `TEMPLATES`).
    Template(usize),
    /// Add a saved preset (index into the preset list).
    Preset(usize),
    /// `수신함 열기` (docs/ask-user-spec.md 4.1).
    Inbox,
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub label: String,
    pub hint: String,
    pub color: Option<u32>,
    pub target: Target,
}

/// Entries matching `query`, best first (everything, in listed order, when it is empty).
pub fn rank(entries: Vec<Entry>, query: &str, limit: usize) -> Vec<Entry> {
    let mut scored: Vec<(i32, usize, Entry)> = entries
        .into_iter()
        .enumerate()
        .filter_map(|(i, e)| {
            let s = fuzzy_score(query, &e.label).map(|s| s + 20).or_else(|| fuzzy_score(query, &e.hint))?;
            Some((s, i, e))
        })
        .collect();
    if !query.trim().is_empty() {
        scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    }
    scored.into_iter().take(limit).map(|(_, _, e)| e).collect()
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    #[default]
    Closed,
    Shortcuts,
    Palette,
}

/// Where the keyboard focus goes once the frame is built (needs a `Window`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FocusTarget {
    Chat,
    NameField,
    Palette,
    Canvas,
    /// The inbox's panel, on its focused card (4.9).
    Inbox,
}

pub struct Overlay {
    pub mode: Mode,
    pub input: Entity<TextInput>,
    pub query: String,
    pub selected: usize,
    /// Keeps keys (Esc) flowing to the overlay while it shows the shortcut sheet.
    pub focus: FocusHandle,
    /// Something to do at the start of the next frame, which has the `Window`.
    pub pending: Option<Target>,
    pub pending_focus: Option<FocusTarget>,
    _subs: Vec<Subscription>,
}

impl Overlay {
    pub fn new(cx: &mut Context<GraphEditor>) -> Self {
        let input = cx.new(|cx| TextInput::new(cx, "", "에이전트·그룹·그래프·명령 찾기…").bare());
        let changed = cx.subscribe(&input, |this: &mut GraphEditor, input, _: &Changed, cx| {
            let q = input.read(cx).text().to_string();
            if this.overlay.query != q {
                this.overlay.query = q;
                this.overlay.selected = 0;
                cx.notify();
            }
        });
        let submit = cx.subscribe(&input, |this: &mut GraphEditor, _, _: &Submit, cx| {
            this.run_selected_palette_entry(cx);
        });
        Self {
            mode: Mode::Closed,
            input,
            query: String::new(),
            selected: 0,
            focus: cx.focus_handle(),
            pending: None,
            pending_focus: None,
            _subs: vec![changed, submit],
        }
    }
}

impl GraphEditor {
    fn palette_entries(&self) -> Vec<Entry> {
        let mut out = Vec::new();
        for n in &self.graph.nodes {
            out.push(Entry {
                label: n.name.clone(),
                hint: format!("에이전트 · {}", n.runtime.label()),
                color: Some(n.runtime.color()),
                target: Target::Node(n.id),
            });
        }
        for g in &self.graph.groups {
            out.push(Entry {
                label: g.name.clone(),
                hint: format!("그룹 · {}명", g.members.len()),
                color: None,
                target: Target::Group(g.id),
            });
        }
        for g in &self.store_index.graphs {
            if g.id != self.active_graph_id {
                out.push(Entry {
                    label: g.name.clone(),
                    hint: "그래프로 전환".to_string(),
                    color: None,
                    target: Target::Graph(g.id.clone()),
                });
            }
        }
        for rt in Runtime::ALL {
            out.push(Entry {
                label: format!("에이전트 추가 · {}", rt.label()),
                hint: "명령".to_string(),
                color: Some(rt.color()),
                target: Target::AddAgent(rt),
            });
        }
        for (i, p) in self.presets.iter().enumerate() {
            out.push(Entry {
                label: format!("프리셋 추가 · {}", p.name),
                hint: p.runtime.label().to_string(),
                color: Some(p.runtime.color()),
                target: Target::Preset(i),
            });
        }
        for (i, t) in super::templates::TEMPLATES.iter().enumerate() {
            out.push(Entry {
                label: format!("템플릿으로 새 그래프 · {}", t.name),
                hint: "명령".to_string(),
                color: None,
                target: Target::Template(i),
            });
        }
        for (label, target) in [
            ("자동 정렬", Target::AutoLayout),
            ("화면에 맞추기", Target::FitView),
            ("타임라인 열기/닫기", Target::Timeline),
            ("터미널 열기/닫기", Target::Terminal),
            ("모든 에이전트 멈춤", Target::StopAll),
            ("저장", Target::Save),
            ("단축키 목록", Target::Shortcuts),
            ("수신함 열기", Target::Inbox),
        ] {
            out.push(Entry { label: label.to_string(), hint: "명령".to_string(), color: None, target });
        }
        out
    }

    fn palette_results(&self) -> Vec<Entry> {
        rank(self.palette_entries(), &self.overlay.query, 12)
    }

    pub(super) fn open_palette(&mut self, _: &OpenPalette, _: &mut Window, cx: &mut Context<Self>) {
        self.overlay.mode = Mode::Palette;
        self.overlay.selected = 0;
        if !self.overlay.query.is_empty() {
            self.overlay.input.update(cx, |t, cx| t.set_text("", cx));
            self.overlay.query.clear();
        }
        self.overlay.pending_focus = Some(FocusTarget::Palette);
        cx.notify();
    }

    pub(super) fn show_shortcuts(&mut self, _: &ShowShortcuts, _: &mut Window, cx: &mut Context<Self>) {
        self.overlay.mode = Mode::Shortcuts;
        self.overlay.pending_focus = Some(FocusTarget::Palette);
        cx.notify();
    }

    pub(super) fn close_palette(&mut self, _: &ClosePalette, _: &mut Window, cx: &mut Context<Self>) {
        self.close_overlay(cx);
    }

    fn close_overlay(&mut self, cx: &mut Context<Self>) {
        if self.overlay.mode != Mode::Closed {
            self.overlay.mode = Mode::Closed;
            self.overlay.pending_focus = Some(FocusTarget::Canvas);
            cx.notify();
        }
    }

    pub(super) fn palette_up(&mut self, _: &PaletteUp, _: &mut Window, cx: &mut Context<Self>) {
        let composing = self.overlay.input.read(cx).is_composing();
        self.overlay.selected = palette_step(self.overlay.selected, 0, true, composing);
        cx.notify();
    }

    pub(super) fn palette_down(&mut self, _: &PaletteDown, _: &mut Window, cx: &mut Context<Self>) {
        let composing = self.overlay.input.read(cx).is_composing();
        if composing {
            return;
        }
        let last = self.palette_results().len().saturating_sub(1);
        self.overlay.selected = palette_step(self.overlay.selected, last, false, composing);
        cx.notify();
    }

    fn run_selected_palette_entry(&mut self, cx: &mut Context<Self>) {
        let results = self.palette_results();
        if let Some(e) = results.get(self.overlay.selected.min(results.len().saturating_sub(1))) {
            self.overlay.pending = Some(e.target.clone());
        }
        self.overlay.mode = Mode::Closed;
        cx.notify();
    }

    /// F2: edit the name of the selected agent/group; with nothing selected, the active graph's.
    /// Ignored while the palette or shortcut sheet is open. The graph's name field only exists in
    /// the navigator, so a closed navigator (or a collapsed workspace) is opened first.
    pub(super) fn rename_selected(&mut self, _: &RenameSelected, window: &mut Window, cx: &mut Context<Self>) {
        if self.overlay.mode != Mode::Closed {
            return;
        }
        match self.selected {
            Some(_) => {
                self.tab = Tab::Settings;
                self.overlay.pending_focus = Some(FocusTarget::NameField);
            }
            None => {
                let id = self.active_graph_id.clone();
                let Some(ws) = self.store_index.graph(&id).map(|m| m.workspace.clone()) else { return };
                self.nav_open = true;
                if self.store_index.workspace(&ws).is_some_and(|w| w.collapsed) {
                    self.toggle_workspace_collapsed(self.active_machine.clone(), ws, cx);
                }
                self.start_rename(self.active_machine.clone(), id, window, cx);
            }
        }
        cx.notify();
    }

    /// Runs what the palette chose and moves focus, at the start of a frame (needs the window).
    pub(super) fn apply_overlay_requests(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(target) = self.overlay.pending.take() {
            match target {
                Target::Node(id) | Target::Group(id) => {
                    self.multi.clear();
                    self.select(Some(id), cx);
                    self.tab = Tab::Activity;
                    self.overlay.pending_focus = Some(FocusTarget::Chat);
                }
                Target::Graph(id) => {
                    self.switch_graph(id, cx);
                }
                Target::AddAgent(rt) => self.add_agent(rt, cx),
                Target::AutoLayout => self.auto_layout(cx),
                Target::Timeline => self.toggle_timeline(cx),
                Target::Terminal => self.toggle_terminal(&ToggleTerminal, window, cx),
                Target::StopAll => self.stop_all(&StopAll, window, cx),
                Target::FitView => self.fit_view_action(&FitView, window, cx),
                Target::Save => self.save(&SaveProject, window, cx),
                Target::Template(i) => self.new_graph_from_template(i, cx),
                Target::Preset(i) => self.add_agent_from_preset(i, cx),
                Target::Shortcuts => {
                    self.overlay.mode = Mode::Shortcuts;
                    self.overlay.pending_focus = Some(FocusTarget::Palette);
                }
                Target::Inbox => self.open_inbox(None, cx),
            }
        }
        match self.overlay.pending_focus.take() {
            Some(FocusTarget::Chat) => window.focus(&self.chat.focus_handle(cx), cx),
            Some(FocusTarget::NameField) => {
                if let Some(f) = self.fields.first() {
                    window.focus(&f.input.focus_handle(cx), cx);
                }
            }
            Some(FocusTarget::Palette) => match self.overlay.mode {
                Mode::Palette => window.focus(&self.overlay.input.focus_handle(cx), cx),
                _ => window.focus(&self.overlay.focus, cx),
            },
            Some(FocusTarget::Canvas) => window.focus(&self.focus, cx),
            Some(FocusTarget::Inbox) if self.inbox.open => window.focus(&self.inbox.focus, cx),
            Some(FocusTarget::Inbox) | None => {}
        }
    }

    /// The modal (dimmed backdrop + panel), or `None` when closed.
    pub(super) fn render_overlay(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let panel = match self.overlay.mode {
            Mode::Closed => return None,
            Mode::Shortcuts => self.render_shortcut_sheet(cx),
            Mode::Palette => self.render_palette(cx),
        };
        Some(
            div()
                .id("overlay")
                .absolute()
                // The wheel must not move the canvas behind.
                .occlude()
                .size_full()
                .top_0()
                .left_0()
                .flex()
                .justify_center()
                .pt(px(90.))
                .bg(alpha(BG, 0xb0))
                .key_context("Palette")
                .track_focus(&self.overlay.focus)
                .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.close_overlay(cx)))
                .child(panel)
                .into_any_element(),
        )
    }

    fn panel(&self) -> gpui::Stateful<gpui::Div> {
        div()
            .id("overlay-panel")
            .w(px(560.))
            .max_w_full()
            .max_h(px(520.))
            .flex()
            .flex_col()
            .rounded_xl()
            .bg(rgb(PANEL))
            .border_1()
            .border_color(rgb(BORDER_STRONG))
            .shadow_md()
            .overflow_hidden()
            // Clicks inside must not reach the backdrop that closes the overlay.
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
    }

    fn render_shortcut_sheet(&self, cx: &mut Context<Self>) -> AnyElement {
        let rows = sheet_rows().into_iter().map(|(keys_text, desc)| {
            div()
                .flex()
                .items_baseline()
                .gap_3()
                .px_4()
                .py_1p5()
                .child(
                    div()
                        .flex_none()
                        .w(px(190.))
                        .text_sm()
                        .font_family(MONO)
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(ACCENT_SOFT))
                        .child(keys_text),
                )
                .child(div().flex_1().min_w_0().text_sm().text_color(rgb(TEXT)).child(desc))
        });
        self.panel()
            .child(
                div()
                    .flex()
                    .items_center()
                    .px_4()
                    .py_3()
                    .border_b_1()
                    .border_color(rgb(BORDER))
                    .child(div().flex_1().font_weight(FontWeight::BOLD).text_color(rgb(TEXT)).child("단축키"))
                    .child(
                        ghost("shortcuts-close")
                            .px_2()
                            .child("×")
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.close_overlay(cx))),
                    ),
            )
            .child(div().id("shortcut-rows").flex_1().min_h_0().overflow_y_scroll().py_1().children(rows))
            .child(div().px_4().py_2().border_t_1().border_color(rgb(BORDER)).text_xs().text_color(rgb(FAINT)).child(
                if cfg!(target_os = "macos") {
                    "텍스트 입력 중에는 Cmd+Z 실행 취소, Option+←/→ 단어 이동 등 일반 편집 키를 써요."
                } else {
                    "텍스트 입력 중에는 Ctrl+Z 실행 취소, Ctrl+←/→ 단어 이동 등 일반 편집 키를 써요."
                },
            ))
            .into_any_element()
    }

    fn render_palette(&self, cx: &mut Context<Self>) -> AnyElement {
        let results = self.palette_results();
        let selected = self.overlay.selected.min(results.len().saturating_sub(1));
        let rows = results.into_iter().enumerate().map(|(i, e)| {
            let on = i == selected;
            let target = e.target.clone();
            div()
                .id(("palette-row", i))
                .flex()
                .items_center()
                .gap_2()
                .px_4()
                .py_1p5()
                .cursor_pointer()
                .when(on, |d| d.bg(rgb(RAISED)))
                .when(!on, |d| d.hover(|s| s.bg(alpha(RAISED, 0x88))))
                .child(match e.color {
                    Some(c) => dot(c, 7.5),
                    None => dot(BORDER_STRONG, 7.5),
                })
                .child(
                    div()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_sm()
                        .font_weight(if on { FontWeight::SEMIBOLD } else { FontWeight::NORMAL })
                        .text_color(rgb(TEXT))
                        .child(e.label),
                )
                .child(div().flex_1())
                .child(div().flex_none().text_xs().text_color(rgb(FAINT)).child(e.hint))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.overlay.pending = Some(target.clone());
                    this.overlay.mode = Mode::Closed;
                    cx.notify();
                }))
        });
        self.panel()
            .child(
                div()
                    .px_4()
                    .py_3()
                    .border_b_1()
                    .border_color(rgb(BORDER))
                    .child(div().text_color(rgb(TEXT)).child(self.overlay.input.clone())),
            )
            .child(div().id("palette-rows").flex_1().min_h_0().overflow_y_scroll().py_1().children(rows))
            .child(
                div()
                    .px_4()
                    .py_1p5()
                    .border_t_1()
                    .border_color(rgb(BORDER))
                    .flex()
                    .gap_3()
                    .text_xs()
                    .line_height(relative(1.4))
                    .text_color(rgb(FAINT))
                    .child("↑↓ 이동")
                    .child("Enter 실행")
                    .child("Esc 닫기"),
            )
            .into_any_element()
    }
}

/// The palette row ↑ (`up`) or ↓ moves to, `last` being the last row. ↑/↓ are the IME's while it
/// composes (they win over the field's own ↑/↓): the row stays.
fn palette_step(selected: usize, last: usize, up: bool, composing: bool) -> usize {
    match (composing, up) {
        (true, _) => selected,
        (false, true) => selected.saturating_sub(1),
        (false, false) => (selected + 1).min(last),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn palette_arrows_while_composing_leave_the_row() {
        for up in [true, false] {
            assert_eq!(palette_step(2, 5, up, true), 2, "up {up}: the IME's");
        }
        assert_eq!(palette_step(2, 5, true, false), 1);
        assert_eq!(palette_step(0, 5, true, false), 0);
        assert_eq!(palette_step(2, 5, false, false), 3);
        assert_eq!(palette_step(5, 5, false, false), 5);
    }

    #[test]
    fn the_cheat_sheet_is_the_shortcut_table() {
        let rows = sheet_rows();
        assert_eq!(rows.len(), SHORTCUTS.len());
        for (row, s) in rows.iter().zip(SHORTCUTS) {
            assert_eq!(row.1, s.desc);
            let keys: Vec<String> = shortcuts::keys(s).iter().map(|k| pretty_key(k)).collect();
            assert_eq!(row.0, keys.join(" / "));
        }
        let mod_key = if cfg!(target_os = "macos") { "Cmd" } else { "Ctrl" };
        assert!(rows.iter().any(|(k, d)| *k == format!("{mod_key}+S") && *d == "저장"));
        assert!(rows.iter().any(|(k, _)| k == "Delete / Backspace"));
        assert!(SHORTCUTS.iter().map(|s| s.bindings.len()).sum::<usize>() >= 20);
    }

    #[test]
    fn prettifies_keystrokes() {
        assert_eq!(pretty_key("ctrl-shift-s"), "Ctrl+Shift+S");
        let mod_key = if cfg!(target_os = "macos") { "Cmd" } else { "Ctrl" };
        assert_eq!(pretty_key("secondary-shift-s"), format!("{mod_key}+Shift+S"));
        assert_eq!(pretty_key("ctrl-."), "Ctrl+.");
        assert_eq!(pretty_key("ctrl--"), "Ctrl+-");
        assert_eq!(pretty_key("ctrl-="), "Ctrl+=");
        assert_eq!(pretty_key("f2"), "F2");
        assert_eq!(pretty_key("escape"), "Esc");
        assert_eq!(pretty_key("shift-/"), "Shift+/");
    }

    #[test]
    fn fuzzy_matches_subsequences_and_prefers_tight_matches() {
        assert!(fuzzy_score("rvw", "reviewer").is_some());
        assert!(fuzzy_score("xyz", "reviewer").is_none());
        assert_eq!(fuzzy_score("", "anything"), Some(0));
        let tight = fuzzy_score("rev", "reviewer").unwrap();
        let loose = fuzzy_score("rev", "r e v").unwrap();
        assert!(tight > loose);
        assert!(fuzzy_score("리뷰", "코드 리뷰어").is_some());
    }

    #[test]
    fn rank_orders_by_score_and_keeps_listed_order_without_a_query() {
        let mk = |l: &str| Entry { label: l.into(), hint: String::new(), color: None, target: Target::Save };
        let all = vec![mk("planner"), mk("code reviewer"), mk("reviewer")];
        let labels = |v: Vec<Entry>| v.into_iter().map(|e| e.label).collect::<Vec<_>>();
        assert_eq!(labels(rank(all.clone(), "", 10)), vec!["planner", "code reviewer", "reviewer"]);
        let ranked = labels(rank(all.clone(), "review", 10));
        assert_eq!(ranked[0], "reviewer");
        assert_eq!(ranked.len(), 2);
        assert_eq!(rank(all, "", 2).len(), 2);
    }
}
