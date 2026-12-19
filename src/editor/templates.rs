//! Starter graphs for the "new graph" flow and reusable agent presets (#26).

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use gpui::{AnyElement, ClickEvent, Context, FontWeight, div, prelude::*, rgb};

use crate::model::{AgentNode, Graph, GroupKind, NODE_H, NODE_W, Runtime};

use super::GraphEditor;
use super::components::{card, chip, dot, ghost};
use super::palette::pretty_key;
use super::theme::{BG, BORDER, BORDER_STRONG, FAINT, MUTED, TEXT};

/// A ready-made graph a new project can start from.
pub struct Template {
    pub name: &'static str,
    pub summary: &'static str,
    pub first_message: &'static str,
    pub build: fn(&mut Graph),
}

pub const TEMPLATES: &[Template] = &[
    Template {
        name: "리뷰 팀",
        summary: "리더가 구현자와 리뷰어에게 나눠 맡기고 결과를 모아요",
        first_message: "이 저장소 구조를 파악하고 개선할 부분 하나를 구현·리뷰해 주세요.",
        build: build_review_team,
    },
    Template {
        name: "조사 → 작성",
        summary: "조사 → 초안 작성 → 검토가 차례로 이어져요",
        first_message: "핵심 주제를 조사해 근거와 함께 짧은 요약 문서를 작성해 주세요.",
        build: build_research_pipeline,
    },
    Template {
        name: "3-런타임 토론",
        summary: "Claude · Codex · Agy가 한 그룹에서 토론해요",
        first_message: "현재 프로젝트의 가장 큰 기술 부채와 우선 해결 방안을 토론해 주세요.",
        build: build_debate,
    },
];

fn set(g: &mut Graph, id: u64, name: &str, description: &str, system_prompt: &str) {
    if let Some(n) = g.node_mut(id) {
        n.name = name.into();
        n.description = description.into();
        n.system_prompt = system_prompt.into();
    }
}

fn build_review_team(g: &mut Graph) {
    let lead = g.add_agent(Runtime::ClaudeCli, 40.0, 190.0);
    let coder = g.add_agent(Runtime::CodexCli, 400.0, 70.0);
    let reviewer = g.add_agent(Runtime::ClaudeCli, 400.0, 310.0);
    set(
        g,
        lead,
        "lead",
        "사용자 요청을 나누고 결과를 모아 답하는 리더",
        "You are the lead. Split the user's task: ask the coder to implement it, then ask the reviewer to review the result. Send both requests with send_message, wait for the replies, fix what the reviewer found by asking the coder again if needed, then give the user one combined answer.",
    );
    set(
        g,
        coder,
        "coder",
        "요청받은 변경을 구현",
        "You implement what the lead asks for in the workspace, then reply with a short summary of the files you changed.",
    );
    set(
        g,
        reviewer,
        "reviewer",
        "변경 내용의 문제점과 개선점을 비판적으로 검토",
        "You review changes critically: look for bugs, missing tests and unclear code. Do not edit files; reply with a prioritized list of findings.",
    );
    if let Some(n) = g.node_mut(reviewer) {
        n.allow_shell = false;
    }
    let _ = g.add_edge(lead, coder);
    let _ = g.add_edge(lead, reviewer);
}

fn build_research_pipeline(g: &mut Graph) {
    let research = g.add_agent(Runtime::ClaudeCli, 40.0, 150.0);
    let writer = g.add_agent(Runtime::ClaudeCli, 400.0, 150.0);
    let editor = g.add_agent(Runtime::CodexCli, 760.0, 150.0);
    set(
        g,
        research,
        "researcher",
        "주제를 조사해 사실과 근거를 정리",
        "You research the topic you are given and collect facts with sources. When done, send your notes to the writer with send_message, then reply to the person who asked.",
    );
    set(
        g,
        writer,
        "writer",
        "조사 내용으로 초안을 작성",
        "You turn research notes into a clear draft. Send the draft to the editor with send_message and reply with the editor's feedback applied.",
    );
    set(
        g,
        editor,
        "editor",
        "초안을 검토하고 고칠 점을 알려줌",
        "You proofread drafts: check accuracy, structure and tone. Reply with concrete edits.",
    );
    for id in [research, writer, editor] {
        if let Some(n) = g.node_mut(id) {
            n.allow_shell = false;
        }
    }
    let _ = g.add_edge(research, writer);
    let _ = g.add_edge(writer, editor);
}

fn build_debate(g: &mut Graph) {
    let gid = g.add_group(GroupKind::Array, 3, Runtime::ClaudeCli, 120.0, 120.0);
    let members = g.group(gid).map(|x| x.members.clone()).unwrap_or_default();
    let roster = [
        (Runtime::ClaudeCli, "claude-debater", "근거와 구조를 중시하는 토론자"),
        (Runtime::CodexCli, "codex-debater", "구현 가능성과 코드 관점의 토론자"),
        (Runtime::Agy, "agy-debater", "다른 시각과 반론을 내는 토론자"),
    ];
    for (id, (rt, name, desc)) in members.into_iter().zip(roster) {
        if let Some(n) = g.node_mut(id) {
            n.runtime = rt;
            n.name = name.into();
            n.description = desc.into();
            n.system_prompt = "You are in a group discussion. Share your view briefly, read the others' replies with post_group, challenge weak points, and converge on one recommendation. The leader gives the final answer to the user.".into();
            n.allow_shell = false;
        }
    }
    if let Some(grp) = g.group_mut(gid) {
        grp.name = "토론".into();
        grp.description = "세 런타임이 같은 질문을 두고 토론해 결론을 내는 팀".into();
    }
}

/// Builds `template` into a fresh graph.
pub fn apply(template: &Template, g: &mut Graph) {
    (template.build)(g);
}

/// Builds `template` into `g`, replacing any runtime listed in `swaps`.
pub fn apply_with_swaps(template: &Template, g: &mut Graph, swaps: &[(Runtime, Runtime)]) {
    apply(template, g);
    if swaps.is_empty() {
        return;
    }
    for node in &mut g.nodes {
        if let Some(&(_, replacement)) = swaps.iter().find(|(from, _)| *from == node.runtime) {
            node.runtime = replacement;
        }
    }
}

/// Collects the distinct runtimes required by `template` by applying it to a scratch [`Graph`].
pub fn required_runtimes(template: &Template) -> Vec<Runtime> {
    let mut scratch = Graph::default();
    apply(template, &mut scratch);
    let mut runtimes = Vec::new();
    for node in &scratch.nodes {
        if !runtimes.contains(&node.runtime) {
            runtimes.push(node.runtime);
        }
    }
    runtimes
}

/// Picks the entry/leader node of a freshly applied template graph (for selection and first-message prefill).
pub fn primary_node(g: &Graph) -> Option<u64> {
    if let Some(leader) = g.groups.first().and_then(|grp| grp.leader()) {
        return Some(leader);
    }
    g.nodes.iter().find(|n| !g.edges.iter().any(|e| e.to == n.id)).or_else(|| g.nodes.first()).map(|n| n.id)
}

/// A saved agent setup that can be added to any graph.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Preset {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub system_prompt: String,
    pub runtime: Runtime,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub effort: String,
    #[serde(default = "yes")]
    pub allow_shell: bool,
    #[serde(default)]
    pub allow_spawn: bool,
}

fn yes() -> bool {
    true
}

impl Preset {
    pub fn from_node(n: &AgentNode) -> Self {
        Self {
            name: n.name.trim().to_string(),
            description: n.description.clone(),
            system_prompt: n.system_prompt.clone(),
            runtime: n.runtime,
            model: n.model.clone(),
            effort: n.effort.clone(),
            allow_shell: n.allow_shell,
            allow_spawn: n.allow_spawn,
        }
    }

    /// Adds an agent with this setup at (x, y); the name gets a number when it is taken.
    pub fn add_to(&self, g: &mut Graph, x: f32, y: f32) -> u64 {
        let id = g.add_agent(self.runtime, x, y);
        // A preset saved before names were checked may not be one now (ask-user spec 5.2):
        // `free_name` makes it one, so a number always makes it free.
        let wanted = if self.name.trim().is_empty() { "agent" } else { self.name.as_str() };
        let name = crate::graph_diff::free_name(g, wanted).unwrap_or_else(|| wanted.trim().to_string());
        if let Some(n) = g.node_mut(id) {
            n.name = name;
            n.description = self.description.clone();
            n.system_prompt = self.system_prompt.clone();
            n.model = self.model.clone();
            n.effort = self.effort.clone();
            n.allow_shell = self.allow_shell;
            n.allow_spawn = self.allow_spawn;
        }
        id
    }
}

/// Saves `p`, replacing a preset of the same name.
pub fn upsert(presets: &mut Vec<Preset>, p: Preset) {
    match presets.iter_mut().find(|x| x.name == p.name) {
        Some(existing) => *existing = p,
        None => presets.push(p),
    }
}

fn presets_path() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(|d| PathBuf::from(d).join("ai-graph").join("presets.json"))
}

/// What loading the preset file found.
#[derive(Debug, Default, PartialEq)]
pub struct LoadedPresets {
    pub presets: Vec<Preset>,
    /// Something the user should hear about (unreadable or corrupt file).
    pub warning: Option<String>,
    /// False when the file exists but could neither be read nor backed up: saving would destroy it.
    pub writable: bool,
}

/// Reads `path`. A missing file is just an empty list. A file that cannot be read or parsed is
/// copied to `<name>.bak` first, so a later save cannot silently destroy it.
pub fn load_from(path: &Path) -> LoadedPresets {
    let ok = |presets| LoadedPresets { presets, warning: None, writable: true };
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return ok(Vec::new()),
        Err(e) => {
            return LoadedPresets {
                presets: Vec::new(),
                warning: Some(format!("프리셋 파일을 읽지 못했어요: {e}. 파일은 건드리지 않고 저장을 막아 둬요.")),
                writable: false,
            };
        }
    };
    match serde_json::from_str::<Vec<Preset>>(&text) {
        Ok(presets) => ok(presets),
        Err(parse_error) => {
            let mut bak = path.as_os_str().to_owned();
            bak.push(".bak");
            match std::fs::copy(path, &bak) {
                Ok(_) => LoadedPresets {
                    presets: Vec::new(),
                    warning: Some(format!(
                        "프리셋 파일이 손상돼 비어 있는 목록으로 시작해요 ({parse_error}). 원본은 {}에 보관했어요.",
                        Path::new(&bak).display()
                    )),
                    writable: true,
                },
                Err(copy_error) => LoadedPresets {
                    presets: Vec::new(),
                    warning: Some(format!(
                        "프리셋 파일이 손상됐고 백업도 만들지 못했어요 ({copy_error}). 원본을 지키려고 저장을 막아 둬요."
                    )),
                    writable: false,
                },
            }
        }
    }
}

pub fn load_presets() -> LoadedPresets {
    match presets_path() {
        Some(p) => load_from(&p),
        None => LoadedPresets { writable: true, ..Default::default() },
    }
}

/// Writes the list to `path`, creating the folder. Errors come back as a one-line message.
pub fn save_to(path: &Path, presets: &[Preset]) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("프리셋 폴더를 만들지 못했어요: {e}"))?;
    }
    let json = serde_json::to_string_pretty(presets).map_err(|e| format!("프리셋을 직렬화하지 못했어요: {e}"))?;
    std::fs::write(path, json).map_err(|e| format!("프리셋 파일을 쓰지 못했어요: {e}"))
}

pub fn save_presets(presets: &[Preset], writable: bool) -> Result<(), String> {
    if !writable {
        return Err("프리셋 파일을 읽거나 백업하지 못해서 덮어쓰지 않아요. 파일을 확인해 주세요.".to_string());
    }
    let path = presets_path().ok_or_else(|| "APPDATA 폴더를 찾지 못해 프리셋을 저장하지 못했어요".to_string())?;
    save_to(&path, presets)
}

impl GraphEditor {
    /// "새 그래프" from a starter template, in the current workspace.
    pub(super) fn new_graph_from_template(&mut self, index: usize, cx: &mut Context<Self>) {
        let ws = self.graph.workspace.clone();
        self.create_graph_in_workspace(ws, Some(index), cx);
    }

    pub(super) fn save_node_as_preset(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(node) = self.graph.node(id) else { return };
        let preset = Preset::from_node(node);
        let name = preset.name.clone();
        let mut next = self.presets.clone();
        upsert(&mut next, preset);
        match save_presets(&next, self.presets_writable) {
            Ok(()) => {
                self.presets = next;
                self.notice(format!(
                    "'{name}' 프리셋으로 저장했어요. 개요나 {}에서 다른 그래프에도 추가할 수 있어요.",
                    pretty_key("secondary-k")
                ));
            }
            Err(e) => self.notice_error(e),
        }
        cx.notify();
    }

    pub(super) fn add_agent_from_preset(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(preset) = self.presets.get(index).cloned() else { return };
        self.pull_runtime_graph(cx);
        let (x, y) = self.free_spot(NODE_W, NODE_H);
        let id = preset.add_to(&mut self.graph, x, y);
        self.sync();
        self.select(Some(id), cx);
        self.tab = super::Tab::Settings;
        cx.notify();
    }

    pub(super) fn delete_preset(&mut self, index: usize, cx: &mut Context<Self>) {
        if index < self.presets.len() {
            let mut next = self.presets.clone();
            let p = next.remove(index);
            match save_presets(&next, self.presets_writable) {
                Ok(()) => {
                    self.presets = next;
                    self.notice(format!("'{}' 프리셋을 지웠어요.", p.name));
                }
                Err(e) => self.notice_error(e),
            }
            cx.notify();
        }
    }

    /// Overview card: starter templates for a new graph, and the saved presets.
    pub(super) fn render_templates_card(&self, cx: &mut Context<Self>) -> AnyElement {
        let templates = TEMPLATES.iter().enumerate().map(|(i, t)| {
            div()
                .id(("tpl", i))
                .flex()
                .flex_col()
                .gap_0p5()
                .px_3()
                .py_2()
                .rounded_lg()
                .bg(rgb(BG))
                .border_1()
                .border_color(rgb(BORDER))
                .cursor_pointer()
                .hover(|s| s.border_color(rgb(BORDER_STRONG)))
                .child(div().text_sm().font_weight(FontWeight::MEDIUM).text_color(rgb(TEXT)).child(t.name))
                .child(div().text_xs().text_color(rgb(MUTED)).child(t.summary))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.new_graph_from_template(i, cx)))
        });
        let presets = self.presets.iter().enumerate().map(|(i, p)| {
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(dot(p.runtime.color(), 7.5))
                .child(div().flex_1().min_w_0().text_sm().text_color(rgb(TEXT)).child(p.name.clone()))
                .child(
                    chip(("preset-add", i), "+ 추가", false)
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.add_agent_from_preset(i, cx))),
                )
                .child(
                    ghost(("preset-del", i))
                        .px_2()
                        .child("×")
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.delete_preset(i, cx))),
                )
        });
        card()
            .gap_2p5()
            .child(
                div().text_sm().font_weight(FontWeight::SEMIBOLD).text_color(rgb(TEXT)).child("템플릿으로 새 그래프"),
            )
            .children(templates)
            .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).text_color(rgb(TEXT)).child("내 프리셋"))
            .when(self.presets.is_empty(), |d| {
                d.child(
                    div().text_xs().text_color(rgb(FAINT)).child("에이전트 설정 탭의 '프리셋으로 저장'으로 만들어요."),
                )
            })
            .children(presets)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn built(t: &Template) -> Graph {
        let mut g = Graph::default();
        apply(t, &mut g);
        g
    }

    #[test]
    fn new_templates_start_with_every_cap_unlimited() {
        for template in TEMPLATES {
            let mut graph = Graph::default();
            (template.build)(&mut graph);
            for kind in [
                crate::model::LimitKind::Nodes,
                crate::model::LimitKind::Children,
                crate::model::LimitKind::Depth,
                crate::model::LimitKind::TotalTurns,
            ] {
                assert!(graph.limits.is_unlimited(kind), "{}", template.name);
            }
            assert!(graph.nodes.iter().all(|n| n.turns_unlimited() && n.timeout_unlimited()), "{}", template.name);
            assert!(graph.groups.iter().all(|g| g.turns_unlimited()), "{}", template.name);
        }
    }

    #[test]
    fn every_template_builds_a_valid_graph() {
        for t in TEMPLATES {
            let g = built(t);
            assert!(!g.nodes.is_empty(), "{}", t.name);
            assert!(!t.first_message.trim().is_empty(), "{}", t.name);
            assert!(primary_node(&g).is_some(), "{}", t.name);
            g.validate_names().unwrap_or_else(|e| panic!("{}: {e}", t.name));
            assert!(g.nodes.iter().all(|n| !n.system_prompt.is_empty()), "{}", t.name);
        }
    }

    #[test]
    fn required_runtimes_and_swaps_work_via_scratch_graph() {
        assert_eq!(required_runtimes(&TEMPLATES[0]), vec![Runtime::ClaudeCli, Runtime::CodexCli]);
        assert_eq!(required_runtimes(&TEMPLATES[1]), vec![Runtime::ClaudeCli, Runtime::CodexCli]);
        assert_eq!(required_runtimes(&TEMPLATES[2]), vec![Runtime::ClaudeCli, Runtime::CodexCli, Runtime::Agy]);

        let mut g = Graph::default();
        apply_with_swaps(&TEMPLATES[0], &mut g, &[(Runtime::CodexCli, Runtime::ClaudeCli)]);
        assert!(g.nodes.iter().all(|n| n.runtime == Runtime::ClaudeCli));
        assert_eq!(primary_node(&g), Some(g.resolve("lead").unwrap().id));
    }

    #[test]
    fn review_team_and_pipeline_are_wired_in_order() {
        let g = built(&TEMPLATES[0]);
        let lead = g.resolve("lead").unwrap().id;
        assert!(g.can_send(lead, g.resolve("coder").unwrap().id));
        assert!(g.can_send(lead, g.resolve("reviewer").unwrap().id));
        let p = built(&TEMPLATES[1]);
        let (r, w, e) =
            (p.resolve("researcher").unwrap().id, p.resolve("writer").unwrap().id, p.resolve("editor").unwrap().id);
        assert!(p.can_send(r, w) && p.can_send(w, e));
        assert!(!p.can_send(e, r));
    }

    #[test]
    fn debate_is_a_three_runtime_array_group() {
        let g = built(&TEMPLATES[2]);
        assert_eq!(g.groups.len(), 1);
        let grp = &g.groups[0];
        assert_eq!(grp.kind, GroupKind::Array);
        let rts: Vec<Runtime> = grp.members.iter().map(|m| g.node(*m).unwrap().runtime).collect();
        assert_eq!(rts, vec![Runtime::ClaudeCli, Runtime::CodexCli, Runtime::Agy]);
        assert!(g.resolve("토론").is_some() || g.group(grp.id).is_some());
    }

    #[test]
    fn preset_round_trips_settings_and_gets_a_unique_name() {
        let mut g = Graph::default();
        let id = g.add_agent(Runtime::CodexCli, 0., 0.);
        {
            let n = g.node_mut(id).unwrap();
            n.name = "tester".into();
            n.system_prompt = "write tests".into();
            n.model = "gpt-x".into();
            n.allow_shell = false;
        }
        let preset = Preset::from_node(g.node(id).unwrap());
        let copy = preset.add_to(&mut g, 100., 100.);
        let n = g.node(copy).unwrap();
        assert_eq!(n.name, "tester-2");
        assert_eq!((n.runtime, n.model.as_str(), n.allow_shell), (Runtime::CodexCli, "gpt-x", false));
        assert_eq!(n.system_prompt, "write tests");
        assert_eq!(preset.add_to(&mut g, 0., 0.), copy + 1);
        assert_eq!(g.node(copy + 1).unwrap().name, "tester-3");
    }

    /// A preset with the longest name, added twice beside its agent, and one saved before names
    /// were checked (too long, on two lines, hidden characters): each gets a name it can have,
    /// with no endless search for a free one (ask-user spec 5.2).
    #[test]
    fn a_preset_with_a_long_or_older_name_gets_a_name_it_can_have() {
        let mut g = Graph::default();
        let id = g.add_agent(Runtime::ClaudeCli, 0., 0.);
        let forty = "n".repeat(40);
        g.node_mut(id).unwrap().name = forty.clone();
        assert!(g.validate_name(&forty, Some(id)).is_ok());
        let preset = Preset::from_node(g.node(id).unwrap());
        let first = preset.add_to(&mut g, 0., 0.);
        let second = preset.add_to(&mut g, 0., 0.);
        let names = [g.node(first).unwrap().name.clone(), g.node(second).unwrap().name.clone()];
        // Taken: made short enough for a number, which the second one needs.
        assert_eq!(names, ["n".repeat(36), format!("{}-2", "n".repeat(36))]);

        let older = Preset { name: format!("old\u{202E}\n{}", "o".repeat(45)), ..preset.clone() };
        for _ in 0..2 {
            let added = older.add_to(&mut g, 0., 0.);
            let name = g.node(added).unwrap().name.clone();
            assert!(g.validate_name(&name, Some(added)).is_ok(), "{name:?}");
            assert!(name.starts_with("old o"), "{name:?}");
        }
        let unnamed = Preset { name: " ".into(), ..preset };
        let added = unnamed.add_to(&mut g, 0., 0.);
        assert_eq!(g.node(added).unwrap().name, "agent");
    }

    #[test]
    fn upsert_replaces_by_name() {
        let mut list = Vec::new();
        let mk = |name: &str, prompt: &str| Preset {
            name: name.into(),
            description: String::new(),
            system_prompt: prompt.into(),
            runtime: Runtime::ClaudeCli,
            model: String::new(),
            effort: String::new(),
            allow_shell: true,
            allow_spawn: false,
        };
        upsert(&mut list, mk("a", "1"));
        upsert(&mut list, mk("b", "1"));
        upsert(&mut list, mk("a", "2"));
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].system_prompt, "2");
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ai-graph-presets-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn sample(name: &str) -> Preset {
        Preset {
            name: name.into(),
            description: String::new(),
            system_prompt: "p".into(),
            runtime: Runtime::ClaudeCli,
            model: String::new(),
            effort: String::new(),
            allow_shell: true,
            allow_spawn: false,
        }
    }

    #[test]
    fn missing_file_is_an_empty_writable_list_and_saves_round_trip() {
        let dir = temp_dir("rt");
        let path = dir.join("nested").join("presets.json");
        let loaded = load_from(&path);
        assert_eq!((loaded.presets.len(), loaded.warning.is_none(), loaded.writable), (0, true, true));
        save_to(&path, &[sample("a"), sample("b")]).unwrap();
        let again = load_from(&path);
        assert_eq!(again.presets, vec![sample("a"), sample("b")]);
        assert!(again.warning.is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_corrupt_file_is_backed_up_before_anything_can_overwrite_it() {
        let dir = temp_dir("bad");
        let path = dir.join("presets.json");
        std::fs::write(&path, "{ not json").unwrap();
        let loaded = load_from(&path);
        assert!(loaded.presets.is_empty() && loaded.writable);
        assert!(loaded.warning.as_deref().is_some_and(|w| w.contains("손상") && w.contains(".bak")));
        assert_eq!(std::fs::read_to_string(dir.join("presets.json.bak")).unwrap(), "{ not json");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn save_failures_and_blocked_saves_come_back_as_errors() {
        assert!(save_presets(&[], false).unwrap_err().contains("덮어쓰지 않아요"));
        let dir = temp_dir("err");
        // The target is a directory, so the write fails.
        let err = save_to(&dir, &[sample("a")]).unwrap_err();
        assert!(err.contains("쓰지 못했어요"));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
