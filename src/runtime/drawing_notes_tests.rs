//! What agents are told about drawings (docs/drawing-spec.md 6; 10 D3, G1 to G5). No CLI runs.

use std::path::Path;

use super::drawing_notes::DrawingTold;
use super::scheduler::{TurnJob, TurnOutcome};
use super::types::LogMeta;
use super::{AgentRuntime, KillReason, LogKind, Status, USER_NAME};
use crate::drawing::guide::{self, HINT, VERSION};
use crate::model::{Graph, Project, Runtime};

const GOOD: &str =
    "```chart\n{\"type\":\"bar\",\"title\":\"제목\",\"x\":[\"a\"],\"series\":[{\"name\":\"s\",\"values\":[1]}]}\n```";
/// Not drawn, each for its own reason.
const BAD: &str = "앞\n```chart\n{\n\"비밀\": 1\n}\n```";
const OPEN: &str = "```chart\n{\"비밀\": 1";
const FLOW: &str = "```mermaid\nflowchart TD\na --> b\n```";
const BAD_FLOW: &str = "```mermaid\nflowchart TD\n비밀 --> b\n```";
const SEQUENCE: &str = "```mermaid\nsequenceDiagram\n비밀->>b: 글\n```";
const GUIDE: &str = "[drawing guide] ";
const FAILED: &str = "[drawing failed] ";
const OTHER: &str = "[drawing note] ";

struct G {
    rt: AgentRuntime,
    id: u64,
    peer: u64,
}

fn agent(runtime: Runtime) -> G {
    let mut g = Graph::default();
    let id = g.add_agent(runtime, 0., 0.);
    let peer = g.add_agent(Runtime::ClaudeCli, 300., 0.);
    g.add_edge(id, peer).unwrap();
    for n in &mut g.nodes {
        n.name = if n.id == id { "dev".into() } else { "qa".into() };
        n.timeout_min = 10_000;
        n.max_turn_wall_min = 10_000;
    }
    let rt = AgentRuntime::inert();
    rt.sync_graph(&g);
    G { rt, id, peer }
}

/// One whose session began before agents were told of drawings.
fn older(runtime: Runtime) -> G {
    let g = agent(runtime);
    let job = g.turn();
    g.says(&job, "done");
    g.restart(|p| p.drawing_told.clear())
}

impl G {
    fn turn(&self) -> TurnJob {
        self.rt.user_message(self.id, "go on".into()).unwrap();
        self.next()
    }

    fn next(&self) -> TurnJob {
        let mut jobs = self.rt.collect_tick_at(crate::quota::now_secs());
        assert_eq!(jobs.len(), 1);
        jobs.remove(0)
    }

    fn log(&self, kind: LogKind, text: &str, peer: Option<&str>) {
        let meta = LogMeta { peer: peer.map(Into::into), ..LogMeta::default() };
        self.rt.lock().nodes.get_mut(&self.id).unwrap().push_log_with(kind, text, meta);
    }

    fn ends(&self, job: &TurnJob, out: TurnOutcome) {
        {
            let mut s = self.rt.lock();
            let n = s.nodes.get_mut(&self.id).unwrap();
            n.session_id = Some("session-1".into());
            n.first_turn_done = true;
        }
        self.rt.finish_turn(self.id, job.turn_seq, out);
    }

    /// The turn ends well, with `text` as its answer.
    fn says(&self, job: &TurnJob, text: &str) {
        self.log(LogKind::Assistant, text, None);
        self.ends(job, TurnOutcome { final_text: text.into(), ..Default::default() });
    }

    fn fails(&self, job: &TurnJob) {
        self.ends(job, TurnOutcome { error: Some("the CLI crashed".into()), ..Default::default() });
        let mut s = self.rt.lock();
        let n = s.nodes.get_mut(&self.id).unwrap();
        n.retry = None;
        n.status = Status::Idle;
    }

    fn told(&self) -> (u32, u32) {
        let told = self.rt.lock().nodes[&self.id].drawing.clone();
        (told.version, told.problems)
    }

    /// Saved to JSON and opened again.
    fn restart(&self, edit: impl FnOnce(&mut Project)) -> G {
        let graph = self.rt.lock().graph.clone();
        let mut project = self.rt.snapshot(&graph);
        edit(&mut project);
        let project = serde_json::from_str(&serde_json::to_string(&project).unwrap()).unwrap();
        let rt = AgentRuntime::inert();
        rt.resume_project(&project, true);
        G { rt, ..*self }
    }
}

/// What the CLI is given as the turn's message.
fn prompt(job: &TurnJob) -> String {
    match job.node.runtime {
        Runtime::CodexCli => super::cli::build_codex_command(job, Path::new("codex")).1,
        Runtime::Agy => super::acp::Acp::new(job).prompt,
        Runtime::ClaudeCli => claude(job, "/usr/bin/claude"),
    }
}

fn claude(job: &TurnJob, program: &str) -> String {
    super::cli::build_claude_command(job, Path::new(program), Path::new("mcp.json")).1
}

// ---- G1: the guide ----

#[test]
fn a_session_from_before_is_given_the_guide_once_and_a_new_one_has_it() {
    for runtime in [Runtime::CodexCli, Runtime::Agy] {
        let g = older(runtime);
        assert_eq!(g.told(), (0, 0));
        let job = g.turn();
        let text = prompt(&job);
        assert_eq!(text.matches(GUIDE).count(), 1, "{runtime:?}: {text}");
        assert!(text.contains(&HINT) && !text.contains("==="), "{text}");
        // Shown nowhere in the chat.
        assert!(!g.rt.lock().nodes[&g.id].log.iter().any(|e| e.text.contains(HINT)));
        g.says(&job, "done");
        assert_eq!(g.told(), (VERSION, 0));
        let job = g.turn();
        assert!(!prompt(&job).contains(GUIDE), "once");
        g.says(&job, "done");
        // Told by another version, whichever is the later one.
        let g = g.restart(|p| p.drawing_told.get_mut(&g.id).unwrap().version = VERSION + 1);
        assert_eq!(prompt(&g.turn()).matches(GUIDE).count(), 1);

        let new = agent(runtime);
        let job = new.turn();
        let text = prompt(&job);
        assert!(text.contains(&HINT) && !text.contains(GUIDE), "in its system prompt");
        assert_eq!(new.told(), (VERSION, 0));
        new.says(&job, "done");
        assert!(!prompt(&new.turn()).contains(GUIDE));
    }
}

#[test]
fn claude_has_it_in_every_turn_s_system_prompt_and_claude_cmd_is_given_it() {
    let g = older(Runtime::ClaudeCli);
    let job = g.turn();
    assert!(!claude(&job, "/usr/bin/claude").contains(HINT));
    assert!(job.system.contains(&HINT));
    let batch = claude(&job, "C:/npm/claude.cmd");
    assert_eq!(batch.matches(GUIDE).count(), 1, "{batch}");
    // Its first turn has the whole system prompt instead.
    let first = claude(&TurnJob { first_turn: true, ..job }, "C:/npm/claude.cmd");
    assert!(!first.contains(GUIDE) && first.contains(&HINT));
}

/// After the setup, the notices and the peers; before the message, whatever comes in front.
#[test]
fn the_guide_comes_right_before_the_message() {
    let g = older(Runtime::CodexCli);
    {
        let mut graph = g.rt.lock().graph.clone();
        graph.node_mut(g.id).unwrap().system_prompt = "New rules.".into();
        graph.node_mut(g.peer).unwrap().description = "tests things".into();
        g.rt.sync_graph(&graph);
    }
    g.rt.lock().add_notice(g.peer, g.id, "알아 두세요", None);
    let job = g.turn();
    let text = prompt(&TurnJob { prompt: format!("먼저 온 글\n\n{}", job.prompt), ..job });
    let at = |what: &str| text.find(what).unwrap_or_else(|| panic!("{what}: {text}"));
    let order = ["[your setup changed]", "먼저 온 글", "[참고]", "[peers changed]", GUIDE, "[request "].map(at);
    assert!(order.is_sorted(), "{order:?}: {text}");
    // The same marker as the turn's other blocks, and nothing between it and the message.
    let nonce = text.split_once("[request ").unwrap().1.split_once('#').unwrap().1[..6].to_string();
    assert!(text.contains(&format!("{}\n\n[request ", guide::hint_note(&nonce))), "{text}");
}

/// What the app adds for a message's files comes after it, and moves the guide nowhere.
#[test]
fn the_guide_comes_before_a_message_with_files() {
    let dir = std::env::temp_dir().join(format!("wovi-drawing-notes-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (image, file) = (dir.join("그림 하나.png"), dir.join("메모 📝.txt"));
    std::fs::write(&image, b"image").unwrap();
    std::fs::write(&file, b"text").unwrap();
    let message = crate::attachments::compose_message_with_images("이걸 봐 주세요 📎", &[image, file]);
    for runtime in [Runtime::CodexCli, Runtime::Agy] {
        let g = older(runtime);
        g.rt.user_message(g.id, message.clone()).unwrap();
        let job = g.next();
        let text = prompt(&job);
        assert!(text.len() > job.prompt.len() + HINT.len(), "the files are told of: {text}");
        let (before, after) = text.split_once(GUIDE).unwrap();
        assert!(!before.contains("이걸 봐"), "{text}");
        let (_, after) = after.split_once("\n--- end #").unwrap();
        assert!(after[6..].starts_with("\n\n[request "), "{text}");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

// ---- G2: what wasn't drawn ----

#[test]
fn the_next_turn_is_told_the_first_reason_of_the_last_one() {
    for runtime in Runtime::ALL {
        let g = agent(runtime);
        let job = g.turn();
        g.says(&job, &format!("{BAD}\n{GOOD}\n{OPEN}"));
        let text = prompt(&g.turn());
        assert_eq!(text.matches(FAILED).count(), 1, "{runtime:?}: {text}");
        assert!(text.contains("2번째 줄") && !text.contains("닫는 줄이 없어서"), "{text}");
        assert!(!text.contains("비밀"), "nothing of the block: {text}");
        assert!(text.contains("```chart with one JSON object") && text.contains("````text"));
        assert!(text.find(FAILED) < text.find("[request ") && !text.contains(GUIDE));
    }
}

/// With how to write that kind, and not the other.
#[test]
fn a_flowchart_that_failed_is_told_of_as_a_chart_is() {
    let g = agent(Runtime::CodexCli);
    let is_told = |answer: &str, job: &TurnJob| {
        g.says(job, answer);
        let job = g.turn();
        let text = prompt(&job);
        let told = (text.matches(FAILED).count(), text.contains("- Flowchart: "), text.contains("- Chart: "));
        assert!(!text.contains("비밀"), "{text}");
        (told, job)
    };
    let job = g.turn();
    let (told, job) = is_told(&format!("{SEQUENCE}\n{BAD_FLOW}\n{BAD}"), &job);
    assert_eq!((told, g.told().1), ((1, true, false), 1));
    let (told, job) = is_told(BAD, &job);
    assert_eq!((told, g.told().1), ((1, false, true), 2), "they count together");
    let (told, _) = is_told(FLOW, &job);
    assert_eq!((told, g.told().1), ((0, false, false), 0), "drawn");
}

/// A sequence diagram is code the user can read: said once in a session, and never as a failure.
#[test]
fn another_diagram_is_told_of_once() {
    let g = agent(Runtime::ClaudeCli);
    g.says(&g.turn(), SEQUENCE);
    let job = g.turn();
    let text = prompt(&job);
    assert_eq!(text.matches(OTHER).count(), 1, "{text}");
    assert!(!text.contains(FAILED) && !text.contains("비밀") && !text.contains("- Flowchart: "), "{text}");
    assert!(text.find(OTHER) < text.find("[request "));
    assert_eq!(g.told(), (VERSION, 0));
    // It may never have read it.
    g.fails(&job);
    let job = g.turn();
    assert!(prompt(&job).contains(OTHER));
    g.says(&job, SEQUENCE);
    let job = g.turn();
    assert!(!prompt(&job).contains("[drawing "), "once");
    g.says(&job, SEQUENCE);
    let g = g.restart(|_| {});
    g.says(&g.turn(), SEQUENCE);
    let job = g.turn();
    assert!(!prompt(&job).contains("[drawing "), "also after a restart");

    // With it, a turn that drew something still ends the count of the failures.
    g.says(&job, BAD);
    let job = g.turn();
    assert_eq!(g.told(), (VERSION, 1));
    g.says(&job, &format!("{SEQUENCE}\n{FLOW}"));
    assert_eq!(g.told(), (VERSION, 0));
}

/// What an open session is told, by the guide it was given (spec 6.1). 0 and 1 don't know of all
/// that is drawn, nor does this app know what a later one told. 2 had the whole format.
#[test]
fn an_open_session_is_given_the_hint_only_if_it_needs_it() {
    for runtime in [Runtime::CodexCli, Runtime::Agy] {
        for (version, is_given) in [(0, true), (1, true), (2, false), (VERSION, false), (VERSION + 1, true)] {
            let g = agent(runtime);
            g.says(&g.turn(), "done");
            let g = g.restart(|p| {
                let told = serde_json::from_str(&format!(r#"{{"version":{version},"problems":2}}"#)).unwrap();
                p.drawing_told.insert(g.id, told);
            });
            let job = g.turn();
            let text = prompt(&job);
            assert_eq!(text.matches(GUIDE).count(), usize::from(is_given), "{runtime:?} {version}: {text}");
            assert_eq!(text.matches(HINT).count(), usize::from(is_given), "{version}");
            assert!(!text.contains("- Flowchart: ") && !text.contains("- Chart: "), "{text}");
            // One that keeps its guide keeps its count of failures too.
            assert_eq!(g.told(), if is_given { (VERSION, 0) } else { (version, 2) });
            g.says(&job, BAD_FLOW);
            let text = prompt(&g.turn());
            assert!(!text.contains(GUIDE) && text.contains(FAILED) && text.contains("- Flowchart: "), "{text}");
        }
    }
}

/// The system prompt says that there is a tool, and leaves how to write one to it.
#[test]
fn the_system_prompt_names_the_tool_and_has_no_format() {
    assert!(HINT.contains("`drawing_guide`") && super::OUR_TOOLS.contains(&"drawing_guide"));
    for runtime in Runtime::ALL {
        let g = agent(runtime);
        let job = g.turn();
        assert_eq!(job.system.matches(HINT).count(), 1);
        for format in ["```", "flowchart TD", "\"series\"", "mermaid"] {
            assert!(!job.system.contains(format), "{format}");
        }
        // Written without the tool, it is drawn, or told of, all the same.
        g.says(&job, &format!("{FLOW}\n{GOOD}"));
        assert!(!prompt(&g.turn()).contains("[drawing "));
    }
}

#[test]
fn three_in_a_row_and_a_drawn_turn_starts_over() {
    let g = agent(Runtime::ClaudeCli);
    let mut told = Vec::new();
    // After each of these answers, is the next turn told?
    let answers =
        [BAD, OPEN, "글뿐", BAD, BAD, "글뿐", BAD, &format!("{GOOD}\n{BAD}"), GOOD, BAD, BAD, BAD, BAD, "글뿐"];
    let mut job = g.turn();
    for answer in answers {
        g.says(&job, answer);
        job = g.turn();
        told.push(prompt(&job).contains(FAILED));
    }
    let (y, n) = (true, false);
    assert_eq!(told, [y, y, n, y, n, n, n, n, n, y, y, y, n, n]);
}

// ---- G3: a turn that fails ----

#[test]
fn a_failed_turn_is_told_it_again_and_does_not_count() {
    let g = older(Runtime::CodexCli);
    let job = g.turn();
    assert_eq!(g.told(), (VERSION, 0));
    g.fails(&job);
    assert_eq!(g.told(), (0, 0));
    let job = g.turn();
    assert!(prompt(&job).contains(GUIDE), "it may never have read it");
    g.says(&job, BAD);

    for _ in 0..4 {
        let job = g.turn();
        assert!(prompt(&job).contains(FAILED));
        assert_eq!(g.told(), (VERSION, 1));
        // What a failed turn wrote says nothing.
        g.log(LogKind::Assistant, OPEN, None);
        g.fails(&job);
        assert_eq!(g.told(), (VERSION, 0));
    }
    let job = g.turn();
    assert!(prompt(&job).contains("2번째 줄"));
    g.says(&job, "done");
    assert_eq!(g.told(), (VERSION, 1));
    assert!(!prompt(&g.turn()).contains(FAILED));
}

/// Cut off to go on with the user's added words: its request goes on in a turn that is told again.
#[test]
fn a_turn_cut_off_for_more_words_is_told_it_again() {
    let g = older(Runtime::CodexCli);
    let cut = |job: &TurnJob| {
        g.rt.lock().nodes.get_mut(&g.id).unwrap().kill_reason = Some(KillReason::Steer);
        g.says(job, OPEN);
    };
    cut(&g.turn());
    assert_eq!(g.told(), (0, 0));
    let job = g.next();
    assert_eq!(prompt(&job).matches(GUIDE).count(), 1);
    g.says(&job, BAD);
    let job = g.turn();
    assert!(prompt(&job).contains("2번째 줄"));
    cut(&job);
    assert_eq!(g.told(), (VERSION, 0));
    assert!(prompt(&g.next()).contains("2번째 줄"), "not what the cut turn wrote");
    assert_eq!(g.told(), (VERSION, 1));
}

#[test]
fn a_stopped_turn_is_not_looked_at() {
    for reason in [KillReason::Stopped, KillReason::Timeout, KillReason::WallClock, KillReason::Deadline] {
        let g = agent(Runtime::CodexCli);
        let job = g.turn();
        g.rt.lock().nodes.get_mut(&g.id).unwrap().kill_reason = Some(reason);
        g.says(&job, BAD);
        g.rt.lock().nodes.get_mut(&g.id).unwrap().status = Status::Idle;
        assert!(!prompt(&g.turn()).contains(FAILED), "{reason:?}");
    }
}

#[test]
fn a_new_session_starts_over() {
    let g = agent(Runtime::CodexCli);
    for _ in 0..3 {
        let job = g.turn();
        g.says(&job, BAD);
    }
    assert_eq!(g.told(), (VERSION, 2));
    g.rt.reset_session(g.id);
    let job = g.turn();
    assert!(!prompt(&job).contains(FAILED), "the new session wrote none");
    assert_eq!(g.told(), (VERSION, 0));
}

// ---- G4: a restart ----

#[test]
fn a_restart_keeps_the_version_and_the_count_and_drops_what_was_not_said() {
    let g = agent(Runtime::CodexCli);
    let job = g.turn();
    g.says(&job, BAD);
    let job = g.turn();
    g.says(&job, BAD);
    assert_eq!(g.told(), (VERSION, 1));
    let g = g.restart(|_| {});
    assert_eq!(g.told(), (VERSION, 1));
    let job = g.turn();
    assert!(!prompt(&job).contains(GUIDE) && !prompt(&job).contains(FAILED));
    g.says(&job, BAD);
    // Cut off by the restart: the turn runs again, so what it was told doesn't count.
    let job = g.turn();
    assert!(prompt(&job).contains(FAILED));
    assert_eq!(g.told(), (VERSION, 2));
    assert_eq!(g.restart(|_| {}).told(), (VERSION, 1));

    let g = older(Runtime::Agy);
    assert!(prompt(&g.turn()).contains(GUIDE));
    let g = g.restart(|_| {});
    assert_eq!(g.told(), (0, 0));
    assert!(prompt(&g.next()).contains(GUIDE));
}

#[test]
fn saves_open_in_the_version_before_and_the_one_after() {
    let g = agent(Runtime::CodexCli);
    let graph = g.rt.lock().graph.clone();
    let save = |g: &G| serde_json::to_value(g.rt.snapshot(&graph)).unwrap();
    // Nothing told: a save like the ones before.
    assert!(save(&g).get("drawing_told").is_none());
    let job = g.turn();
    g.says(&job, BAD);
    let mut saved = save(&g);
    assert_eq!(saved["drawing_told"][g.id.to_string()], serde_json::json!({ "version": VERSION, "problems": 0 }));
    // Fields this version doesn't know are passed over, as that before passes over this one's.
    saved["drawing_told"][g.id.to_string()]["later"] = serde_json::json!({ "a": 1 });
    saved["later"] = serde_json::json!([1]);
    let project: Project = serde_json::from_value(saved).unwrap();
    assert_eq!(project.drawing_told[&g.id].version, VERSION);
    let told: DrawingTold = serde_json::from_str("{}").unwrap();
    assert!(told.is_empty());
}

// ---- G5: what is looked at ----

#[test]
fn only_what_the_agent_wrote_for_others_is_looked_at() {
    let sent = |peer: &str| (format!("→ {peer} (req 7): {BAD}"), Some(peer.to_string()));
    let cases = [
        ("a request", LogKind::SendOut, sent("qa"), true),
        ("a notice", LogKind::SendOut, (format!("→ qa (알림): {BAD}"), Some("qa".into())), true),
        ("an answer", LogKind::ReplyOut, sent(USER_NAME), true),
        ("a question to the user", LogKind::SendOut, sent(USER_NAME), false),
        ("a request it got", LogKind::RequestIn, (BAD.into(), Some("qa".into())), false),
        ("a reply it got", LogKind::ReplyIn, (BAD.into(), Some("qa".into())), false),
        ("the user's words", LogKind::UserIn, (BAD.into(), None), false),
        ("thinking", LogKind::Thinking, (BAD.into(), None), false),
        ("a tool", LogKind::Tool, (BAD.into(), None), false),
        ("its output", LogKind::ToolResult, (BAD.into(), None), false),
        ("the app's line", LogKind::System, (BAD.into(), None), false),
        ("an error", LogKind::Error, (BAD.into(), None), false),
    ];
    for (what, kind, (text, peer), looked_at) in cases {
        let g = agent(Runtime::CodexCli);
        let job = g.turn();
        g.log(kind, &text, peer.as_deref());
        g.says(&job, "done");
        assert_eq!(prompt(&g.turn()).contains(FAILED), looked_at, "{what}");
    }
    // A text between its steps shows as code (1.4); the answer after them is drawn.
    let g = agent(Runtime::CodexCli);
    let job = g.turn();
    g.log(LogKind::Assistant, BAD, None);
    g.log(LogKind::Tool, "$ ls", None);
    g.says(&job, GOOD);
    assert!(!prompt(&g.turn()).contains(FAILED));
}

/// The real tools' lines, and an earlier turn's texts are not this one's.
#[test]
fn what_the_tools_send_is_looked_at_for_its_own_turn() {
    let g = agent(Runtime::CodexCli);
    let job = g.turn();
    g.rt.tool_notify(g.id, "qa", BAD, None).unwrap();
    g.says(&job, "보냈어요");
    let job = g.turn();
    assert!(prompt(&job).contains("2번째 줄"));
    let request = g.rt.lock().nodes[&g.id].active.unwrap();
    g.rt.tool_reply(g.id, request, OPEN).unwrap();
    g.says(&job, "답했어요");
    let job = g.turn();
    assert!(prompt(&job).contains("닫는 줄이 없어서") && !prompt(&job).contains("2번째 줄"));
    g.says(&job, "done");
    assert!(!prompt(&g.turn()).contains(FAILED));
}
