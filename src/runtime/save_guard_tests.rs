//! The editor's first saves after its backend starts again (request 332): agents an agent added
//! with `edit_graph` must survive a save that only changes the limits. A real backend over HTTP,
//! restarted from its store as the remote update does, and a mirror driven the way the editor
//! drives it (`src/editor/mod.rs` `sync`, `pull_runtime_graph`; `machines_ui.rs` `commit_view`).

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use serde_json::json;

use super::AgentRuntime;
use crate::daemon::Hub;
use crate::model::{Graph, LimitKind, Runtime};
use crate::remote::{RemoteClient, RemoteServer};
use crate::store::{Store, StoreIndex};

/// How long a step may take on a busy machine.
const WAIT: Duration = Duration::from_secs(60);

/// A backend machine: its store, the running backend and how it is reached.
struct Machine {
    dir: PathBuf,
    graph_id: String,
    token: String,
    port: u16,
    hub: Arc<Hub>,
    server: RemoteServer,
    head: u64,
}

impl Machine {
    /// A graph with `head`, which may edit the graph, and `dev`; no CLI is ever started.
    fn new(tag: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("aig-save-guard-{tag}-{}-{n}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        let store = Store::in_dir(dir.clone());
        let mut g = Graph::default();
        let head = g.add_agent(Runtime::ClaudeCli, 0.0, 0.0);
        let dev = g.add_agent(Runtime::ClaudeCli, 0.0, 200.0);
        for (id, name) in [(head, "head"), (dev, "dev")] {
            let node = g.node_mut(id).unwrap();
            node.name = name.into();
            node.max_turns = 0;
        }
        g.node_mut(head).unwrap().allow_edit_graph = true;
        let project = crate::model::Project { graph: g, ..Default::default() };
        let meta = store.create_graph(&mut StoreIndex::default(), "", "t", &project).unwrap();
        let hub = Hub::open(store).unwrap();
        let server = RemoteServer::start("127.0.0.1:0", None, hub.clone()).unwrap();
        let (token, port) = (server.token().to_string(), server.port());
        Self { dir, graph_id: meta.id, token, port, hub, server, head }
    }

    fn backend(&self) -> AgentRuntime {
        self.hub.graph(&self.graph_id).unwrap().rt.clone()
    }

    fn client(&self) -> RemoteClient {
        RemoteClient::new(self.port, self.token.clone()).with_timeout(WAIT)
    }

    /// The backend's revision. Read on its own: a lock guard in a call's argument would be held
    /// for the whole call.
    fn rev(&self) -> u64 {
        self.backend().lock().graph_rev
    }

    fn stored(&self) -> Graph {
        self.backend().lock().graph.clone()
    }

    /// What head did: three agents and four lines with `edit_graph`. Returns the agents' ids.
    fn agent_adds(&self) -> Vec<u64> {
        let rt = self.backend();
        let rev = rt.lock().graph_rev;
        let changes = json!([
            {"op": "add_agent", "name": "a1", "description": "one"},
            {"op": "add_agent", "name": "a2", "description": "two"},
            {"op": "add_agent", "name": "a3", "description": "three"},
            {"op": "add_edge", "from": "head", "to": "a1"},
            {"op": "add_edge", "from": "head", "to": "a2"},
            {"op": "add_edge", "from": "head", "to": "a3"},
            {"op": "add_edge", "from": "a1", "to": "dev"},
        ]);
        rt.tool_edit_graph(self.head, &json!({ "rev": rev, "changes": changes })).unwrap();
        let g = rt.lock().graph.clone();
        ["a1", "a2", "a3"].iter().map(|name| g.nodes.iter().find(|n| n.name == *name).unwrap().id).collect()
    }

    /// The remote update: the backend saves everything and stops, and a new one starts from the
    /// same store, on the same port and with the same token (`same_port`) or on another one, as
    /// a new tunnel has.
    fn restart(&mut self, same_port: bool) {
        self.server.stop();
        self.hub.shutdown();
        self.hub = Hub::open(Store::in_dir(self.dir.clone())).unwrap();
        let addr = if same_port { format!("127.0.0.1:{}", self.port) } else { "127.0.0.1:0".into() };
        // Other tests run meanwhile: one may hold the freed port for a moment (a server on port 0,
        // a connection's own end), which the real backend's machine doesn't have.
        let deadline = Instant::now() + WAIT;
        self.server = loop {
            match RemoteServer::start(&addr, Some(self.token.clone()), self.hub.clone()) {
                Ok(server) => break server,
                Err(_) if same_port && Instant::now() < deadline => std::thread::sleep(Duration::from_millis(50)),
                Err(e) => panic!("{e:#}"),
            }
        };
        self.port = self.server.port();
    }
}

impl Drop for Machine {
    fn drop(&mut self) {
        self.server.stop();
        self.hub.shutdown();
        std::fs::remove_dir_all(&self.dir).ok();
    }
}

/// The editor's copy of the graph and the revision it has seen, used as the editor uses them.
struct Editor {
    rt: AgentRuntime,
    graph: Graph,
    rev: u64,
}

impl Editor {
    /// `commit_view`: a new connection, then the graph on screen taken as the editor's own.
    fn open(m: &Machine) -> Self {
        let rt = AgentRuntime::attach(m.client(), &m.graph_id).unwrap();
        let (graph, rev) = rt.editor_graph();
        Self { rt, graph, rev }
    }

    /// `commit_view` on the same graph over a new connection: what the old one did not send goes
    /// along, then the editor takes the graph on screen.
    fn reconnect(&mut self, m: &Machine) {
        let rt = AgentRuntime::attach(m.client(), &m.graph_id).unwrap();
        rt.adopt_unsent(&self.rt);
        let old = std::mem::replace(&mut self.rt, rt);
        old.shutdown();
        (self.graph, self.rev) = self.rt.editor_graph();
    }

    /// `pull_runtime_graph`.
    fn pull(&mut self) {
        if let Some(g) = self.rt.take_graph_update(&mut self.rev) {
            self.graph = g;
        }
    }

    /// The four `제한 없음` chips of the overview card, clicked one after another: each changes
    /// the editor's graph and saves it, without taking in the backend's graph first
    /// (`sidebar.rs` "lim-unlimited").
    fn all_limits_off(&mut self) {
        for kind in [LimitKind::Nodes, LimitKind::Children, LimitKind::Depth, LimitKind::TotalTurns] {
            self.graph.limits.set_unlimited(kind, true);
            self.rt.sync_editor(&mut self.graph, &mut self.rev);
        }
        self.rt.wait_sent();
    }

    /// Until the mirror shows what the backend has at revision `rev` or later.
    fn wait_for_rev(&self, rev: u64) {
        let deadline = Instant::now() + WAIT;
        while self.rt.lock().graph_rev < rev {
            assert!(
                Instant::now() < deadline,
                "the mirror never got revision {rev}: it has {} ({:?})",
                self.rt.lock().graph_rev,
                self.rt.binding().map(|b| b.last_error())
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for Editor {
    fn drop(&mut self) {
        self.rt.shutdown();
    }
}

/// The agents and lines head added are all on the backend, and the limits are off.
fn assert_kept(m: &Machine, added: &[u64], what: &str) {
    let g = m.stored();
    for id in added {
        assert!(g.node(*id).is_some(), "{what}: agent {id} was deleted");
    }
    assert_eq!(g.edges.len(), 4, "{what}: lines were deleted: {:?}", g.edges);
    for kind in [LimitKind::Nodes, LimitKind::Children, LimitKind::Depth, LimitKind::TotalTurns] {
        assert!(g.limits.is_unlimited(kind), "{what}: {kind:?} is still limited");
    }
}

/// The remote update with the editor up to date: a new tunnel, so a new connection
/// (`commit_view` with `adopt_unsent`), then the four chips.
#[test]
fn a_restart_and_a_new_connection_keep_what_an_agent_added() {
    let mut m = Machine::new("new-conn");
    let mut editor = Editor::open(&m);
    let added = m.agent_adds();
    editor.wait_for_rev(m.rev());
    editor.pull();
    assert!(added.iter().all(|id| editor.graph.node(*id).is_some()), "the editor shows them");
    m.restart(false);
    assert!(added.iter().all(|id| m.stored().node(*id).is_some()), "the new backend read them from its store");
    editor.reconnect(&m);
    editor.all_limits_off();
    assert_kept(&m, &added, "new connection");
}

/// The same, with an editor that never took in what head added before the backend stopped.
#[test]
fn a_restart_and_a_new_connection_keep_what_the_editor_never_saw() {
    let mut m = Machine::new("new-conn-stale");
    let mut editor = Editor::open(&m);
    let added = m.agent_adds();
    m.restart(false);
    editor.reconnect(&m);
    editor.all_limits_off();
    assert_kept(&m, &added, "new connection, editor behind");
}

/// The tunnel comes back on the same port: the old connection follows the new backend.
#[test]
fn a_restart_on_the_same_connection_keeps_what_an_agent_added() {
    for pulled in [true, false] {
        let mut m = Machine::new(if pulled { "same-conn" } else { "same-conn-stale" });
        let mut editor = Editor::open(&m);
        let added = m.agent_adds();
        if pulled {
            editor.wait_for_rev(m.rev());
            editor.pull();
        }
        m.restart(true);
        editor.wait_for_rev(m.rev());
        // The chips are clicked before the editor takes the new graph in.
        editor.all_limits_off();
        assert_kept(&m, &added, if pulled { "same connection" } else { "same connection, editor behind" });
    }
}

/// The chips clicked while the backend is down: the saves wait, and go to the new backend.
#[test]
fn saves_made_while_the_backend_restarts_keep_what_an_agent_added() {
    let mut m = Machine::new("while-down");
    let mut editor = Editor::open(&m);
    let added = m.agent_adds();
    editor.wait_for_rev(m.rev());
    editor.pull();
    m.server.stop();
    m.hub.shutdown();
    for kind in [LimitKind::Nodes, LimitKind::Children, LimitKind::Depth, LimitKind::TotalTurns] {
        editor.graph.limits.set_unlimited(kind, true);
        editor.rt.sync_editor(&mut editor.graph, &mut editor.rev);
    }
    m.hub = Hub::open(Store::in_dir(m.dir.clone())).unwrap();
    m.server = RemoteServer::start("127.0.0.1:0", Some(m.token.clone()), m.hub.clone()).unwrap();
    m.port = m.server.port();
    editor.reconnect(&m);
    editor.rt.wait_sent();
    assert_kept(&m, &added, "saved while down");
}

/// A connection the editor has not taken a graph from yet compares the editor's next save with
/// the graph on screen (`mirror.rs` `push_graph`: no view, so `s.graph`). An editor that still
/// holds the graph from before the restart, without head's agents, then deletes them: its save
/// says "these are gone", and the backend does what a save says (`graph_merge.rs` `save_diff`).
#[test]
fn a_first_save_on_a_new_connection_does_not_delete_what_the_editor_never_had() {
    let mut m = Machine::new("no-view");
    let mut editor = Editor::open(&m);
    let added = m.agent_adds();
    m.restart(false);
    // A new connection whose graph the editor did not take: it keeps its own, older one.
    let rt = AgentRuntime::attach(m.client(), &m.graph_id).unwrap();
    rt.adopt_unsent(&editor.rt);
    let old = std::mem::replace(&mut editor.rt, rt);
    old.shutdown();
    assert!(added.iter().all(|id| editor.graph.node(*id).is_none()), "the editor's copy is from before");
    editor.all_limits_off();
    assert_kept(&m, &added, "first save without a view");
}
