//! A session that reads its system prompt only when it begins (Codex, Antigravity, Windows'
//! `claude.cmd`) is told a changed name, role or instructions at its next turn (graph-edit spec
//! 4.1, stage 3 of 9).

use std::path::Path;

use super::scheduler::{TurnJob, TurnOutcome};
use super::{AgentRuntime, Status};
use crate::model::{AgentNode, Graph, Project, Runtime};

const HEADER: &str = "[your setup changed] since your last turn · #";

struct G {
    rt: AgentRuntime,
    id: u64,
}

fn agent(runtime: Runtime) -> G {
    let mut g = Graph::default();
    let id = g.add_agent(runtime, 0., 0.);
    let n = g.node_mut(id).unwrap();
    n.name = "dev".into();
    n.description = "builds things".into();
    n.system_prompt = "Write Rust.".into();
    n.timeout_min = 10_000;
    n.max_turn_wall_min = 10_000;
    let rt = AgentRuntime::inert();
    rt.sync_graph(&g);
    G { rt, id }
}

impl G {
    /// The next turn's job, for a message of the user.
    fn turn(&self) -> TurnJob {
        self.rt.user_message(self.id, "go on".into()).unwrap();
        let mut jobs = self.rt.collect_tick_at(crate::quota::now_secs());
        assert_eq!(jobs.len(), 1);
        jobs.remove(0)
    }

    /// The turn ends well; its CLI said which session it is.
    fn ok(&self, job: &TurnJob) {
        self.rt.finish_turn(self.id, job.turn_seq, TurnOutcome { final_text: "done".into(), ..Default::default() });
        let mut s = self.rt.lock();
        let n = s.nodes.get_mut(&self.id).unwrap();
        n.session_id = Some("session-1".into());
        n.first_turn_done = true;
    }

    fn fails(&self, job: &TurnJob) {
        let out = TurnOutcome { error: Some("the CLI crashed".into()), ..Default::default() };
        self.rt.finish_turn(self.id, job.turn_seq, out);
        let mut s = self.rt.lock();
        let n = s.nodes.get_mut(&self.id).unwrap();
        n.retry = None;
        n.status = Status::Idle;
    }

    /// The user changes the agent on the screen (or an agent with `edit_graph`): the graph the
    /// runtime has is all either path leaves.
    fn change(&self, edit: impl FnOnce(&mut AgentNode)) {
        let mut g = self.rt.lock().graph.clone();
        edit(g.node_mut(self.id).unwrap());
        self.rt.sync_graph(&g);
    }

    fn restart(&self, edit: impl FnOnce(&mut Project)) -> G {
        let graph = self.rt.lock().graph.clone();
        let mut project = self.rt.snapshot(&graph);
        edit(&mut project);
        let rt = AgentRuntime::inert();
        rt.resume_project(&project, true);
        G { rt, id: self.id }
    }
}

/// The note a job carries, as its runtime would put it before the message.
fn told(job: &TurnJob) -> Option<String> {
    job.setup_note.clone().filter(|_| !job.first_turn)
}

#[test]
fn codex_is_told_a_changed_setup_once_at_its_next_turn() {
    let g = agent(Runtime::CodexCli);
    let first = g.turn();
    assert!(first.first_turn && first.setup_note.is_none(), "a new session reads its system prompt");
    g.ok(&first);
    let same = g.turn();
    assert_eq!(told(&same), None, "nothing changed");
    g.ok(&same);

    g.change(|n| {
        n.name = "dev-ui".into();
        n.description = "builds screens".into();
        n.system_prompt = "Write GPUI code.\nKeep it small.".into();
    });
    let job = g.turn();
    let note = told(&job).expect("told at the next turn");
    let nonce = note.strip_prefix(HEADER).unwrap().lines().next().unwrap().to_string();
    assert_eq!(
        note,
        format!(
            "{HEADER}{nonce}\nYou are now \"dev-ui\". Role: builds screens\nYour instructions now replace the earlier ones:\nWrite GPUI code.\nKeep it small.\n--- end #{nonce}"
        )
    );
    // In front of the message Codex gets.
    let (_, prompt) = super::cli::build_codex_command(&job, Path::new("codex"));
    assert!(prompt.starts_with(&format!("{note}\n\n")), "{prompt}");
    assert!(prompt.contains("go on"));
    g.ok(&job);
    let next = g.turn();
    assert_eq!(told(&next), None, "once");
    g.ok(&next);

    // A change of what the session isn't told about the agent is no setup change.
    g.change(|n| {
        n.model = "gpt-x".into();
        n.x = 99.;
    });
    let job = g.turn();
    assert_eq!(told(&job), None);
    g.ok(&job);

    // Instructions emptied: said so.
    g.change(|n| {
        n.description.clear();
        n.system_prompt.clear();
    });
    let job = g.turn();
    assert!(told(&job).unwrap().contains(
        "You are now \"dev-ui\".\nYour instructions now replace the earlier ones:\n(no instructions of your own now)\n"
    ));
}

#[test]
fn a_failed_turn_tells_it_again_and_a_restart_does_not() {
    let g = agent(Runtime::CodexCli);
    let job = g.turn();
    g.ok(&job);
    g.change(|n| n.system_prompt = "New rules.".into());
    let job = g.turn();
    assert!(told(&job).is_some());
    g.fails(&job);
    let again = g.turn();
    assert!(told(&again).unwrap().contains("New rules."), "the failed turn may never have read it");
    g.ok(&again);

    // Told and saved: a restart tells nothing again.
    let g = g.restart(|_| {});
    let job = g.turn();
    assert_eq!(told(&job), None);
    g.ok(&job);

    // A turn the shutdown cut off: what it was told counts as not yet told.
    g.change(|n| n.system_prompt = "Newer rules.".into());
    let cut = g.turn();
    assert!(told(&cut).is_some());
    let g = g.restart(|_| {});
    let job = g.turn();
    assert!(told(&job).unwrap().contains("Newer rules."));
}

#[test]
fn a_new_session_and_an_older_save_are_told_nothing() {
    // The user starts a new session: it reads the system prompt.
    let g = agent(Runtime::Agy);
    let job = g.turn();
    g.ok(&job);
    g.change(|n| n.system_prompt = "Other rules.".into());
    {
        let mut s = g.rt.lock();
        let n = s.nodes.get_mut(&g.id).unwrap();
        n.session_id = None;
        n.first_turn_done = false;
    }
    let job = g.turn();
    assert!(job.first_turn && job.setup_note.is_none());
    g.ok(&job);
    let job = g.turn();
    assert_eq!(told(&job), None, "the new session read the current one");
    g.ok(&job);

    // Saved by an older version, which kept no value: what there is now counts as told.
    let g = g.restart(|p| {
        assert!(!p.setup_seen.is_empty());
        p.setup_seen.clear();
        p.graph.nodes[0].system_prompt = "Changed while the old version ran.".into();
    });
    let job = g.turn();
    assert!(!job.first_turn);
    assert_eq!(told(&job), None);
    g.ok(&job);
    g.change(|n| n.system_prompt = "And now changed here.".into());
    assert!(told(&g.turn()).is_some(), "from then on, as any other");
}

/// Antigravity gets it in front of its message; Claude only when run through `claude.cmd`, as
/// it is given the current system prompt every turn otherwise.
#[test]
fn antigravity_and_claude_cmd_are_told_and_claude_is_not() {
    let g = agent(Runtime::Agy);
    let job = g.turn();
    g.ok(&job);
    g.change(|n| n.system_prompt = "Agy rules.".into());
    let job = g.turn();
    let note = told(&job).unwrap();
    let acp = super::acp::Acp::new(&job);
    assert!(acp.prompt.starts_with(&format!("{note}\n\n")), "{}", acp.prompt);

    let g = agent(Runtime::ClaudeCli);
    let job = g.turn();
    g.ok(&job);
    g.change(|n| n.system_prompt = "Claude rules.".into());
    let job = g.turn();
    let note = told(&job).expect("the backend can't tell how the CLI is started");
    let config = Path::new("mcp.json");
    let (_, plain) = super::cli::build_claude_command(&job, Path::new("/usr/bin/claude"), config);
    assert!(!plain.contains(HEADER), "{plain}");
    let (_, batch) = super::cli::build_claude_command(&job, Path::new("C:/npm/claude.cmd"), config);
    assert!(batch.starts_with(&format!("{note}\n\n")), "{batch}");
    // Its first turn has the whole system prompt instead.
    let first = TurnJob { first_turn: true, ..job };
    let (_, first) = super::cli::build_claude_command(&first, Path::new("C:/npm/claude.cmd"), config);
    assert!(!first.contains(HEADER));
}

/// Blank lines or spaces around the instructions are no change (the system prompt trims them),
/// also for a session told before they were trimmed in the hash.
#[test]
fn blank_lines_around_the_instructions_are_no_change_also_from_an_older_save() {
    let g = agent(Runtime::CodexCli);
    let first = g.turn();
    g.ok(&first);
    g.change(|n| n.system_prompt = "\n  Write Rust.\n\n".into());
    let job = g.turn();
    assert_eq!(told(&job), None, "only blank lines");
    g.ok(&job);

    // An older backend saved the hash with the instructions as they were (trailing newline).
    g.change(|n| n.system_prompt = "Write Rust.\n".into());
    let untrimmed = {
        let n = g.rt.lock().graph.node(g.id).unwrap().clone();
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for part in [n.name.trim(), "\u{0}", n.description.trim(), "\u{0}", n.system_prompt.as_str()] {
            for b in part.bytes() {
                h ^= u64::from(b);
                h = h.wrapping_mul(0x0100_0000_01b3);
            }
        }
        h
    };
    assert_ne!(untrimmed, super::scheduler::setup_hash(&g.rt.lock().graph.node(g.id).unwrap().clone()));
    let g = g.restart(|p| {
        p.setup_seen.insert(g.id, untrimmed);
    });
    g.rt.lock().nodes.get_mut(&g.id).unwrap().first_turn_done = true;
    g.rt.lock().nodes.get_mut(&g.id).unwrap().session_id = Some("session-1".into());
    let job = g.turn();
    assert_eq!(told(&job), None, "told the same before the hash trimmed it");
    g.ok(&job);
    // A real change after that is still told.
    g.change(|n| n.system_prompt = "Write Go.\n".into());
    assert!(told(&g.turn()).is_some());
}
