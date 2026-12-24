//! Graphs the window has left with something still unsent: an edit made just before the connection
//! dropped, say. The window shows another graph by then, so nobody waits for the old mirror; it is
//! kept here until its backend can be reached again and has taken everything, or until that can't
//! happen any more, which the user is told.

use std::time::{Duration, Instant};

use super::AgentRuntime;
use crate::machines::MachineId;
use crate::remote::{RemoteApiError, log_original};

/// Before trying again to reach a graph that didn't answer.
const RETRY: Duration = Duration::from_secs(10);

/// An action (stop, archive, …) that waited longer than this isn't sent any more; an edit always is.
const ACTIONS_FOR: Duration = Duration::from_secs(10 * 60);

/// A graph as the window shows it: where it is, what the user calls both, and its mirror.
pub struct Shown {
    pub machine: MachineId,
    pub label: String,
    pub graph: String,
    pub name: String,
    pub rt: AgentRuntime,
}

struct Left {
    key: u64,
    shown: Shown,
    /// A new connection for it is being made.
    opening: bool,
    retry_at: Option<Instant>,
    /// The user knows that something isn't saved yet.
    told: bool,
    /// The backend refused some of it.
    refused: bool,
    since: Instant,
}

impl Left {
    /// What the user reads when it can't be sent now, unless they know or there is nothing.
    fn tell(&mut self) -> Option<String> {
        let what = self.shown.rt.binding()?.unsent_summary().filter(|_| !self.told)?;
        self.told = true;
        let Shown { name, label, .. } = &self.shown;
        Some(format!("'{name}'에 아직 저장하지 못한 변경이 있어요 ({what}). {label}에 다시 연결되면 저장해요."))
    }

    fn drop_stale_actions(&self, now: Instant) {
        if let Some(b) = self.shown.rt.binding().filter(|_| now.duration_since(self.since) > ACTIONS_FOR) {
            b.drop_actions();
        }
    }

    fn lost(&self, why: &str) -> Option<String> {
        let what = self.shown.rt.binding()?.unsent_summary()?;
        Some(format!("'{}'의 변경을 저장하지 못했어요 ({what}): {why}", self.shown.name))
    }
}

/// What became of a graph left behind.
#[derive(Debug, PartialEq, Eq)]
pub enum LeftNote {
    Saved(String),
    Problem(String),
}

/// One that a new connection should be made for, with [`AgentRuntime::attach_to_send`].
#[derive(Debug, PartialEq, Eq)]
pub struct Due {
    pub key: u64,
    pub machine: MachineId,
    pub graph: String,
}

#[derive(Default)]
pub struct LeftGraphs {
    items: Vec<Left>,
    last_key: u64,
}

impl LeftGraphs {
    /// The window goes from one graph to another (or none), which may be the same one on a new
    /// connection: what didn't get out moves to the new mirror if that is of the same graph, and
    /// is kept here otherwise. Ends the old mirror. Returns what to tell the user.
    pub fn switch(&mut self, from: Shown, machine: &MachineId, graph: &str, to: &AgentRuntime) -> Option<String> {
        let same = |s: &Shown| s.machine == *machine && s.graph == graph;
        let stays = same(&from);
        if stays {
            to.adopt_unsent(&from.rt);
        }
        // What was left before is older, and goes out first.
        for i in (0..self.items.len()).rev() {
            if same(&self.items[i].shown) {
                let l = self.items.remove(i);
                l.drop_stale_actions(Instant::now());
                to.adopt_unsent(&l.shown.rt);
            }
        }
        from.rt.shutdown();
        // One without an id was deleted.
        if stays || from.graph.is_empty() { None } else { self.keep(from) }
    }

    /// Keeps `shown` if it has something unsent. Its mirror may still be sending it.
    pub fn keep(&mut self, shown: Shown) -> Option<String> {
        let b = shown.rt.binding()?;
        if !b.unsent_work() {
            return None;
        }
        b.tell_refused();
        let connected = b.is_connected();
        let known = self.items.iter().position(|l| l.shown.rt.binding().is_some_and(|o| std::sync::Arc::ptr_eq(o, b)));
        let i = known.unwrap_or_else(|| {
            self.last_key += 1;
            self.items.push(Left {
                key: self.last_key,
                shown,
                opening: false,
                retry_at: None,
                told: false,
                refused: false,
                since: Instant::now(),
            });
            self.items.len() - 1
        });
        if connected { None } else { self.items[i].tell() }
    }

    /// The connection to `machine` is gone. Returns what to tell the user.
    pub fn disconnected(&mut self, machine: &MachineId) -> Vec<String> {
        let of = self.items.iter_mut().filter(|l| l.shown.machine == *machine);
        of.filter_map(|l| {
            l.shown.rt.binding()?.mark_disconnected("");
            l.tell()
        })
        .collect()
    }

    /// Those whose old connection sends nothing more while their machine can be reached: `port`
    /// is that of a machine's present connection. They count as being opened from now on.
    pub fn due(&mut self, now: Instant, port: impl Fn(&MachineId) -> Option<u16>) -> Vec<Due> {
        let mut due = Vec::new();
        for l in &mut self.items {
            let (Some(port), Some(b)) = (port(&l.shown.machine), l.shown.rt.binding()) else { continue };
            if b.client.port() != port {
                b.mark_disconnected("");
            }
            // One being sent right now comes back to its queue first if it fails.
            if l.opening || b.is_connected() || b.is_sending() || l.retry_at.is_some_and(|t| now < t) {
                continue;
            }
            l.drop_stale_actions(now);
            l.opening = true;
            due.push(Due { key: l.key, machine: l.shown.machine.clone(), graph: l.shown.graph.clone() });
        }
        due
    }

    /// The connection [`LeftGraphs::due`] asked for: everything unsent goes out over it.
    pub fn opened(&mut self, key: u64, got: anyhow::Result<AgentRuntime>, now: Instant) -> Option<LeftNote> {
        let Some(i) = self.items.iter().position(|l| l.key == key) else {
            // The user opened that graph meanwhile, and its mirror took everything over.
            if let Ok(rt) = got {
                rt.shutdown();
            }
            return None;
        };
        let l = &mut self.items[i];
        l.opening = false;
        match got {
            Ok(rt) => {
                if let Some(b) = rt.binding() {
                    b.tell_refused();
                }
                rt.adopt_unsent(&l.shown.rt);
                // It still sends what it has.
                rt.shutdown();
                l.shown.rt = rt;
                None
            }
            Err(e) if e.downcast_ref::<RemoteApiError>().is_some_and(|e| e.status == 404) => {
                self.items.remove(i).lost("그래프가 지워졌어요").map(LeftNote::Problem)
            }
            Err(e) => {
                log_original(&e);
                l.retry_at = Some(now + RETRY);
                None
            }
        }
    }

    /// Lets go of those whose backend has answered everything, with what it said about them.
    pub fn settle(&mut self) -> Vec<LeftNote> {
        let mut notes = Vec::new();
        self.items.retain_mut(|l| {
            let Some(b) = l.shown.rt.binding() else { return false };
            // First, as the last answer brings its notes along.
            let done = !b.unsent_work();
            let said = b.take_notes();
            l.refused |= !said.is_empty();
            if done && l.told && !l.refused {
                notes.push(LeftNote::Saved(format!("'{}'에 저장하지 못했던 변경을 저장했어요.", l.shown.name)));
            }
            notes.extend(said.into_iter().map(|n| LeftNote::Problem(format!("'{}': {n}", l.shown.name))));
            !done
        });
        notes
    }

    /// `machine` was removed from the app. Returns what was lost with it.
    pub fn forget_machine(&mut self, machine: &MachineId) -> Vec<String> {
        self.items
            .extract_if(.., |l| l.shown.machine == *machine)
            .filter_map(|l| l.lost("연결할 PC를 목록에서 지웠어요"))
            .collect()
    }

    /// The user deleted `graph`: what was unsent of it goes too.
    pub fn forget_graph(&mut self, machine: &MachineId, graph: &str) {
        self.items.retain(|l| l.shown.machine != *machine || l.shown.graph != graph);
    }

    /// What is lost if the app closes now, besides the graph on screen: each graph's name with it.
    pub fn unsaved(&self) -> Vec<String> {
        let of = |l: &Left| Some(format!("'{}' ({})", l.shown.name, l.shown.rt.binding()?.unsent_summary()?));
        self.items.iter().filter_map(of).collect()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::daemon::Hub;
    use crate::model::{Graph, Project, Runtime};
    use crate::remote::{RemoteClient, RemoteServer};
    use crate::store::{Store, StoreIndex};

    const WAIT: Duration = Duration::from_secs(60);

    /// A PC with graphs `a` and `b`, reached over connections that come and go.
    struct Pc {
        dir: std::path::PathBuf,
        hub: Arc<Hub>,
        server: Option<RemoteServer>,
        token: String,
        a: String,
        b: String,
    }

    impl Pc {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("aig-left-{tag}-{}", std::process::id()));
            std::fs::remove_dir_all(&dir).ok();
            let store = Store::in_dir(dir.clone());
            let mut index = StoreIndex::default();
            let [a, b] = ["a", "b"].map(|name| {
                let mut graph = Graph::default();
                let node = graph.add_agent(Runtime::ClaudeCli, 0.0, 0.0);
                graph.node_mut(node).unwrap().max_turns = 0; // never launches a CLI
                let project = Project { graph, ..Default::default() };
                store.create_graph(&mut index, "", name, &project).unwrap().id
            });
            let hub = Hub::open(store).unwrap();
            let server = RemoteServer::start("127.0.0.1:0", None, hub.clone()).unwrap();
            let token = server.token().to_string();
            Self { dir, hub, server: Some(server), token, a, b }
        }

        fn port(&self) -> u16 {
            self.server.as_ref().unwrap().port()
        }

        fn attach(&self, graph: &str) -> AgentRuntime {
            AgentRuntime::attach(self.client(), graph).unwrap()
        }

        fn client(&self) -> RemoteClient {
            RemoteClient::new(self.port(), self.token.clone()).with_timeout(WAIT)
        }

        fn drop_connection(&mut self) {
            self.server.take().unwrap().stop();
        }

        fn connect(&mut self) {
            self.server = Some(RemoteServer::start("127.0.0.1:0", Some(self.token.clone()), self.hub.clone()).unwrap());
        }

        /// Graph `a`, whose edit (an agent called "late") didn't get out before the connection went.
        fn a_with_an_unsent_edit(&mut self) -> AgentRuntime {
            let rt = self.attach(&self.a);
            self.drop_connection();
            rt.binding().unwrap().mark_disconnected("");
            let (mut g, mut rev) = rt.editor_graph();
            let id = g.add_agent(Runtime::CodexCli, 9.0, 9.0);
            g.node_mut(id).unwrap().name = "late".into();
            rt.sync_editor(&mut g, &mut rev);
            assert!(rt.binding().unwrap().unsent_work() && !self.arrived());
            settled(&rt);
            rt
        }

        fn arrived(&self) -> bool {
            self.hub.graph(&self.a).unwrap().rt.lock().graph.nodes.iter().any(|n| n.name == "late")
        }

        /// The window's round every two seconds (`send_left`), until nothing is left.
        fn rounds(&self, left: &mut LeftGraphs) -> Vec<LeftNote> {
            let deadline = Instant::now() + WAIT;
            let mut notes = Vec::new();
            while !left.items.is_empty() {
                assert!(Instant::now() < deadline, "still left behind");
                for due in left.due(Instant::now(), |_| Some(self.port())) {
                    let got = AgentRuntime::attach_to_send(self.client(), &due.graph);
                    notes.extend(left.opened(due.key, got, Instant::now()));
                }
                notes.extend(left.settle());
                std::thread::sleep(Duration::from_millis(10));
            }
            notes
        }
    }

    impl Drop for Pc {
        fn drop(&mut self) {
            if let Some(s) = self.server.take() {
                s.stop();
            }
            self.hub.shutdown();
            std::fs::remove_dir_all(&self.dir).ok();
        }
    }

    /// Nothing is on its way any more: the last try came back, and the dead connection takes no next.
    fn settled(rt: &AgentRuntime) {
        let deadline = Instant::now() + WAIT;
        while rt.binding().unwrap().is_sending() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn box_() -> MachineId {
        MachineId::Remote("box".into())
    }

    fn shown(graph: &str, rt: &AgentRuntime) -> Shown {
        Shown { machine: box_(), label: "Box".into(), graph: graph.into(), name: "가".into(), rt: rt.clone() }
    }

    /// Request 606: an edit of A, the connection drops, B is chosen and fails, `다시 시도` opens B
    /// over the next connection. A's edit still arrives.
    #[test]
    fn an_edit_arrives_though_another_graph_was_opened_after_the_connection_dropped() {
        let mut pc = Pc::new("other");
        let a = pc.a_with_an_unsent_edit();
        pc.connect();
        let b = pc.attach(&pc.b);
        let mut left = LeftGraphs::default();
        let told = left.switch(shown(&pc.a, &a), &box_(), &pc.b, &b).unwrap();
        assert!(told.contains("'가'") && told.contains("late") && told.contains("Box에 다시 연결되면"), "{told}");
        assert_eq!(left.unsaved(), ["'가' (late)"]);

        // Not while the machine is away.
        assert_eq!(left.due(Instant::now(), |_| None), []);
        let notes = pc.rounds(&mut left);
        assert_eq!(notes, [LeftNote::Saved("'가'에 저장하지 못했던 변경을 저장했어요.".into())]);
        assert!(pc.arrived());
        b.shutdown();
    }

    /// While B still doesn't open, A's edit is sent all the same, and once.
    #[test]
    fn an_edit_arrives_while_the_other_graph_keeps_failing_and_only_once() {
        let mut pc = Pc::new("failing");
        let a = pc.a_with_an_unsent_edit();
        pc.connect();
        let mut left = LeftGraphs::default();
        assert!(left.keep(shown(&pc.a, &a)).is_some());
        assert_eq!(left.keep(shown(&pc.a, &a)), None, "said and kept once");
        assert_eq!(left.items.len(), 1);
        pc.rounds(&mut left);
        assert!(pc.arrived() && !a.binding().unwrap().unsent_work());
        // B opened after all: nothing is left to keep.
        let b = pc.attach(&pc.b);
        assert_eq!(left.switch(shown(&pc.a, &a), &box_(), &pc.b, &b), None);
        assert!(left.items.is_empty());
        let lates = pc.hub.graph(&pc.a).unwrap().rt.lock().graph.nodes.iter().filter(|n| n.name == "late").count();
        assert_eq!(lates, 1);
        b.shutdown();
    }

    /// The user goes back to A before the round came: its new mirror shows and sends the edit, and
    /// the connection being made for it is let go.
    #[test]
    fn opening_the_graph_again_takes_the_edit_over() {
        let mut pc = Pc::new("back");
        let a = pc.a_with_an_unsent_edit();
        pc.connect();
        let b = pc.attach(&pc.b);
        let mut left = LeftGraphs::default();
        left.switch(shown(&pc.a, &a), &box_(), &pc.b, &b);
        let due = left.due(Instant::now(), |_| Some(pc.port()));
        assert_eq!(due.len(), 1);
        assert_eq!(left.due(Instant::now(), |_| Some(pc.port())), [], "one connection at a time");
        // The same graph of another machine is another graph.
        let other = MachineId::Remote("other".into());
        left.switch(shown(&pc.b, &b), &other, &pc.a, &AgentRuntime::inert());
        assert_eq!(left.items.len(), 1);

        let again = pc.attach(&pc.a);
        left.switch(shown(&pc.b, &b), &box_(), &pc.a, &again);
        assert!(left.items.is_empty());
        assert!(again.lock().graph.nodes.iter().any(|n| n.name == "late"), "on screen at once");
        assert_eq!(left.opened(due[0].key, Ok(pc.attach(&pc.a)), Instant::now()), None);
        again.wait_sent();
        assert!(pc.arrived());
        again.shutdown();
    }

    #[test]
    fn what_can_never_be_saved_is_told_by_name() {
        let mut pc = Pc::new("never");
        let a = pc.a_with_an_unsent_edit();
        let mut left = LeftGraphs::default();
        left.keep(shown(&pc.a, &a));
        // No answer: later again.
        let now = Instant::now();
        let port = |_: &MachineId| Some(1);
        let key = left.due(now, port)[0].key;
        assert_eq!(left.opened(key, Err(anyhow::anyhow!("no answer")), now), None);
        assert_eq!((left.due(now, port).len(), left.due(now + RETRY, port).len()), (0, 1));
        // The graph is gone.
        let gone = RemoteApiError::refused(404, "unknown graph");
        let Some(LeftNote::Problem(said)) = left.opened(key, Err(gone.into()), now) else { panic!("not told") };
        assert_eq!(said, "'가'의 변경을 저장하지 못했어요 (late): 그래프가 지워졌어요");
        assert!(left.items.is_empty());
        // The machine was removed.
        left.keep(shown(&pc.a, &a));
        assert!(left.forget_machine(&MachineId::Local).is_empty());
        assert_eq!(left.forget_machine(&box_()).len(), 1);
        assert!(left.items.is_empty() && left.unsaved().is_empty());
        a.shutdown();
    }

    /// Review 607: an action the backend refuses is not "saved", whatever else arrives.
    #[test]
    fn a_refused_action_is_told_and_not_called_saved() {
        let mut pc = Pc::new("refused");
        let a = pc.a_with_an_unsent_edit();
        a.set_archived(999, true);
        let mut left = LeftGraphs::default();
        let told = left.keep(shown(&pc.a, &a)).unwrap();
        assert!(told.contains("late, 동작 1개"), "{told}");
        pc.connect();
        let notes = pc.rounds(&mut left);
        assert!(pc.arrived());
        let [LeftNote::Problem(said)] = &notes[..] else { panic!("{notes:?}") };
        assert!(said.starts_with("'가': 보관 바꾸기 실패: ") && said.contains("#999"), "{said}");
    }

    /// `모두 중지` of an hour ago doesn't stop what runs now; the edit made with it still arrives.
    #[test]
    fn an_old_action_is_dropped_and_said_while_the_edit_is_sent() {
        let mut pc = Pc::new("stale");
        let a = pc.a_with_an_unsent_edit();
        a.stop_all();
        let mut left = LeftGraphs::default();
        left.keep(shown(&pc.a, &a));
        pc.connect();
        let later = Instant::now() + ACTIONS_FOR + Duration::from_secs(1);
        let due = left.due(later, |_| Some(pc.port()));
        left.opened(due[0].key, AgentRuntime::attach_to_send(pc.client(), &due[0].graph), later);
        let notes = pc.rounds(&mut left);
        let [LeftNote::Problem(said)] = &notes[..] else { panic!("{notes:?}") };
        assert!(said.contains("하지 않은 동작이 있어요: 모두 중지"), "{said}");
        assert!(pc.arrived());
    }

    /// Left while connected, the old mirror sends the rest by itself; the drop comes after.
    #[test]
    fn a_connection_lost_right_after_leaving_a_graph_loses_nothing() {
        let mut pc = Pc::new("after");
        let a = pc.attach(&pc.a);
        a.binding().unwrap().hold_sending(true);
        let (mut g, mut rev) = a.editor_graph();
        let id = g.add_agent(Runtime::CodexCli, 9.0, 9.0);
        g.node_mut(id).unwrap().name = "late".into();
        a.sync_editor(&mut g, &mut rev);
        let mut left = LeftGraphs::default();
        assert_eq!(left.switch(shown(&pc.a, &a), &box_(), "", &AgentRuntime::inert()), None, "it is on its way");
        assert_eq!(left.items.len(), 1);
        pc.drop_connection();
        settled(&a);
        assert_eq!(left.disconnected(&box_()).len(), 1);
        assert_eq!(left.disconnected(&box_()).len(), 0, "told once");
        pc.connect();
        pc.rounds(&mut left);
        assert!(pc.arrived());
    }
}
