//! Remote control: an authenticated HTTP/JSON API with an embedded web console, an SSH tunnel
//! manager, and a tiny HTTP client for driving another machine's `ai-graph`.
//!
//! The server listens on 127.0.0.1 by default; reach it from elsewhere through
//! `ssh -N -L <port>:127.0.0.1:<port> user@host`. Every `/api/*` call needs the header
//! `Authorization: Bearer <token>`; only the console page (`GET /`) takes `?token=<token>`.

use std::io::{Read as _, Write as _};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{Context as _, bail};
use serde_json::{Value, json};

use crate::client::{DirEntry, DirListing};
use crate::daemon::Hub;
use crate::model::{NODE_H, Runtime};
use crate::runtime::{AgentRuntime, InboxItem, Party};
use crate::terminal::{TermLineKind, TerminalRunner};
#[cfg(test)]
pub(crate) use routes::add_agent_with as test_add_agent;
#[cfg(test)]
pub(crate) use routes::full_log_response as test_full_log;

/// Default bind address: loopback only, so the API is reached through an SSH tunnel.
pub const DEFAULT_BIND: &str = "127.0.0.1:7878";
/// Maximum request body size (5 MiB so a 3 MiB base64 image + JSON wrapper fits cleanly).
const MAX_BODY_BYTES: u64 = 5 * 1024 * 1024;
/// Maximum HTTP response size accepted by `RemoteClient` (16 MiB).
const MAX_RESPONSE_BYTES: usize = 16 * 1024 * 1024;
/// Maximum file size served by `GET /api/attachments/raw` (8 MiB).
const MAX_RAW_ATTACHMENT_BYTES: u64 = 8 * 1024 * 1024;
/// Requests returned by `/api/state` (most recent).
const MAX_STATE_REQUESTS: usize = 200;
/// Terminal lines returned by `/api/terminal`.
const MAX_TERM_LINES: usize = 1000;
/// Child directories returned by the backend filesystem browser.
const MAX_FS_DIRS: usize = 200;
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

mod brief;
mod client;
mod drawing;
mod jobs;
mod mirror_log;
mod once;
mod phone_port;
mod routes;
mod server;
mod tunnel;
mod uploads;

use brief::*;
pub use client::*;
use jobs::flow;
pub use once::Once;
pub use phone_port::PhonePort;
use routes::*;
pub(crate) use routes::{encode_base64, redact_log_secrets};
pub use server::*;
pub use tunnel::*;

// ───────────────────────────── tests ─────────────────────────────

#[cfg(test)]
mod tests {
    mod body_cleanup;
    mod brief;
    mod drawing;
    mod jobs;
    mod log_parts;
    mod phone;
    mod phone_routes;
    mod sent_twice;
    mod stopping;
    mod uploads;

    use super::*;
    use crate::model::Graph;
    use crate::runtime::LogKind;

    struct Fixture {
        rt: AgentRuntime,
        server: RemoteServer,
        node: u64,
        hub: Arc<Hub>,
        dir: std::path::PathBuf,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            self.server.stop();
            self.hub.shutdown();
            std::fs::remove_dir_all(&self.dir).ok();
            for uploaded in self.hub.phone.uploads.folders() {
                std::fs::remove_dir_all(uploaded).ok();
            }
        }
    }

    /// One agent with `max_turns = 0`, so messages are recorded but no CLI is ever launched.
    fn fixture() -> Fixture {
        fixture_with_nodes(0).0
    }

    /// The same, with `extra` more agents; returns their ids.
    fn fixture_with_nodes(extra: usize) -> (Fixture, Vec<u64>) {
        fixture_opened(extra, |store| Hub::open(store).expect("hub"))
    }

    /// `open` opens the store, which has the graph by then.
    fn fixture_opened(extra: usize, open: impl FnOnce(crate::store::Store) -> Arc<Hub>) -> (Fixture, Vec<u64>) {
        let mut g = Graph::default();
        let node = g.add_agent(Runtime::ClaudeCli, 0.0, 0.0);
        let n = g.node_mut(node).unwrap();
        n.name = "boss".into();
        n.max_turns = 0;
        let others: Vec<u64> = (0..extra)
            .map(|i| {
                let id = g.add_agent(Runtime::ClaudeCli, 0.0, 100.0 * (i + 1) as f32);
                let n = g.node_mut(id).unwrap();
                n.name = format!("agent-{i}");
                n.max_turns = 0;
                id
            })
            .collect();
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "aig-remote-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let store = crate::store::Store::in_dir(dir.clone());
        let mut index = crate::store::StoreIndex::default();
        let project = crate::model::Project { graph: g, ..Default::default() };
        let meta = store.create_graph(&mut index, "", "test", &project).unwrap();
        store.set_active(&mut index, Some(meta.id)).unwrap();
        let hub = open(store);
        let rt = hub.active().unwrap().rt.clone();
        let server = RemoteServer::start("127.0.0.1:0", None, hub.clone()).expect("server");
        (Fixture { rt, server, node, hub, dir }, others)
    }

    /// How long a test's request may take in all. A real client gives up after 5 s; a test
    /// machine under load can take longer than that to answer, which is no failure of the code
    /// tested. Tests that check a wait was short say so with their own clock.
    pub(super) const TEST_TIMEOUT: Duration = Duration::from_secs(60);

    pub(super) fn test_client(port: u16, token: String) -> RemoteClient {
        RemoteClient::new(port, token).with_timeout(TEST_TIMEOUT)
    }

    fn client(f: &Fixture) -> RemoteClient {
        test_client(f.server.port(), f.server.token().to_string())
    }

    /// The app's connection to the fixture's backend, with a test's time limit.
    fn connect(f: &Fixture, label: &str) -> crate::client::Backend {
        let mut backend =
            crate::client::connect_remote(f.server.port(), f.server.token().to_string(), label.into()).unwrap();
        backend.client = backend.client.with_timeout(TEST_TIMEOUT);
        backend
    }

    #[test]
    fn the_features_are_read_when_the_app_connects_here_and_over_ssh() {
        let f = fixture();
        assert!(connect(&f, "pc").can_steer());
        let info = crate::daemon::DaemonInfo {
            pid: std::process::id(),
            port: f.server.port(),
            token: f.server.token().to_string(),
            ..Default::default()
        };
        assert!(crate::client::attach_daemon(info).can_steer());
    }

    #[test]
    fn a_cli_is_updated_over_the_api_and_the_backend_stays_up_meanwhile() {
        use crate::runtime::cli_jobs::{JobState, fake::FakeCli};
        let cli = FakeCli::new(Some("1.0"));
        cli.put("gate", "");
        let store = crate::store::Store::in_dir(cli.dir.join("store"));
        let hub = Hub::open_with(store, cli.sources(String::new())).unwrap();
        let server = RemoteServer::start("127.0.0.1:0", None, hub.clone()).unwrap();
        let client = test_client(server.port(), server.token().to_string());
        let post = |path: &str| client.call("POST", path, Some(&json!({})));
        let refused = |path: &str| post(path).unwrap_err().downcast::<RemoteApiError>().unwrap();
        let job = || hub.health().runtimes.into_iter().find(|h| h.runtime == Runtime::CodexCli).unwrap().job;

        assert_eq!(hub.health().actions, ["install", "update"]);
        assert_eq!(refused("/api/runtime/rm/install").status, 404);
        assert_eq!(refused("/api/runtime/codex/cancel").status, 409);
        let report = post("/api/runtime/codex/update").unwrap();
        assert_eq!(report["runtimes"][1]["job"]["kind"], "update");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while job().unwrap().state != JobState::Running {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let no = refused("/api/shutdown");
        assert!(no.status == 409 && no.message.contains("업데이트가 진행 중"), "{}", no.message);
        assert!(!hub.quit_requested());
        cli.remove("gate");
        while job().unwrap().active() {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert_eq!(job().unwrap().state, JobState::Unchanged);
        post("/api/shutdown").unwrap();
        assert!(hub.quit_requested());
        assert_eq!(refused("/api/runtime/codex/update").status, 409, "not while stopping");
        hub.shutdown();
        server.stop();
    }

    /// Each node's defaults in `/api/health` say the runtime the backend read them for: the one the
    /// node has in the backend's graph when it answers.
    #[test]
    fn health_says_which_runtime_a_nodes_defaults_were_read_for() {
        let f = fixture();
        let runtime_of = |report: &Value| {
            let w = report["workdirs"].as_array().unwrap().iter().find(|w| w["node_id"] == f.node).unwrap();
            w["runtime"].clone()
        };
        let health = || client(&f).call("GET", "/api/health", None).unwrap();
        assert_eq!(runtime_of(&health()), json!("ClaudeCli"));
        f.rt.lock().graph.node_mut(f.node).unwrap().runtime = Runtime::CodexCli;
        assert_eq!(runtime_of(&health()), json!("CodexCli"));
        let w = f.hub.health().workdirs.into_iter().find(|w| w.node_id == f.node).unwrap();
        assert_eq!(w.runtime, Some(Runtime::CodexCli));
    }

    #[test]
    fn graph_status_counts_retrying_nodes_apart_from_errors() {
        let f = fixture();
        let id = f.hub.active().unwrap().id.clone();
        {
            let mut s = f.rt.lock();
            let n = s.nodes.get_mut(&f.node).unwrap();
            n.status = crate::runtime::Status::Error;
            n.retry = Some(crate::runtime::RetryState {
                kind: crate::runtime::health::FailureKind::Network,
                attempt: 1,
                at_ms: i64::MAX,
            });
        }
        let status = f.hub.graphs_status();
        assert_eq!(status[&id]["retrying"], 1);
        assert_eq!(status[&id]["errors"], 0);
        assert_eq!(status[&id]["error_nodes"], json!([]));
        assert_eq!(client(&f).fetch_state().unwrap()["nodes"][0]["retry"]["attempt"], 1);
        f.rt.lock().nodes.get_mut(&f.node).unwrap().retry = None;
        let status = f.hub.graphs_status();
        assert_eq!(status[&id]["error_nodes"][0]["name"], "boss");
        assert_eq!(status[&id]["answered"], Value::Null);
        assert_eq!((status[&id]["retrying"].as_u64(), status[&id]["errors"].as_u64()), (Some(0), Some(1)));
    }

    #[test]
    fn reset_usage_is_authenticated_graph_scoped_and_forwarded_by_mirrors() {
        let f = fixture();
        let first = f.hub.active().unwrap().id.clone();
        let created = f.hub.store_op("create_graph", &json!({ "name": "another graph" })).unwrap();
        let second = created["graph"].as_str().unwrap();
        let other = f.hub.graph(second).unwrap().rt.clone();
        f.hub.store_op("set_active", &json!({ "id": first })).unwrap();
        let usage = crate::runtime::Usage {
            input_tokens: 100,
            output_tokens: 10,
            cost_usd: 0.5,
            has_usage: true,
            has_cost: true,
        };
        {
            let mut s = f.rt.lock();
            s.total_usage = usage;
            s.nodes.get_mut(&f.node).unwrap().usage = usage;
            s.graph.limits.max_tokens = 100;
        }
        other.lock().total_usage = usage;
        let c = client(&f);
        let anonymous = test_client(f.server.port(), "wrong".into());
        assert_eq!(anonymous.request_raw("POST", "/api/reset_usage", None).unwrap().0, 401);
        assert_eq!(f.rt.lock().total_usage, usage);

        let mirror = AgentRuntime::attach(c.clone(), &first).unwrap();
        assert_eq!(mirror.lock().budget_fraction(), Some(1.1));
        let generation = mirror.snapshot_generation();
        mirror.reset_usage();
        mirror.wait_sent();
        assert_eq!(f.rt.lock().total_usage, crate::runtime::Usage::default());
        assert_eq!(other.lock().total_usage, usage, "a graph's reset cannot affect another graph");
        let deadline = Instant::now() + TEST_TIMEOUT;
        loop {
            let s = mirror.lock();
            if s.total_usage == crate::runtime::Usage::default() {
                assert_eq!(s.nodes[&f.node].usage, crate::runtime::Usage::default());
                assert_eq!(s.budget_fraction(), None);
                assert!(s.nodes[&f.node].log.iter().any(|entry| entry.kind == LogKind::System
                    && entry.text == "↺ 사용량(토큰·비용) 예산을 0으로 초기화했어요"));
                assert_eq!(mirror.snapshot_generation(), generation, "usage reset should re-arm thresholds normally");
                break;
            }
            drop(s);
            assert!(Instant::now() < deadline, "the reset snapshot never reached the mirror");
            std::thread::sleep(Duration::from_millis(20));
        }
        mirror.shutdown();

        f.rt.lock().total_usage = usage;
        assert_eq!(c.call("POST", &format!("/api/g/{second}/reset_usage"), None).unwrap(), json!({ "ok": true }));
        assert_eq!(other.lock().total_usage, crate::runtime::Usage::default());
        assert_eq!(f.rt.lock().total_usage, usage);
        assert_eq!(c.call("POST", "/api/reset_usage", None).unwrap(), json!({ "ok": true }));
        assert_eq!(f.rt.lock().total_usage, crate::runtime::Usage::default());
    }

    fn fs_endpoint(path: &Path) -> String {
        // Encode every byte here so the HTTP tests are independent of the client's encoder.
        let encoded: String = path.to_string_lossy().bytes().map(|byte| format!("%{byte:02X}")).collect();
        format!("/api/fs/list?path={encoded}")
    }

    #[test]
    fn fs_list_filters_sorts_and_marks_directories_without_an_active_graph() {
        let f = fixture();
        let browse = f.dir.join("browse");
        std::fs::create_dir(&browse).unwrap();
        for name in ["z-last", "alpha", "Bravo", "project", "marker-file", ".secret"] {
            std::fs::create_dir(browse.join(name)).unwrap();
        }
        std::fs::create_dir(browse.join("project").join(".ai-graph")).unwrap();
        std::fs::write(browse.join("marker-file").join(".ai-graph"), b"not a directory").unwrap();
        std::fs::write(browse.join("ordinary-file"), b"not a directory").unwrap();

        let graph = f.hub.active().unwrap().id.clone();
        f.hub.store_op("delete_graph", &json!({ "id": graph })).unwrap();
        assert!(f.hub.active().is_err(), "filesystem routes must not require a graph");

        let listing: DirListing =
            serde_json::from_value(client(&f).call("GET", &fs_endpoint(&browse.join(".")), None).unwrap()).unwrap();
        let resolved = browse.canonicalize().unwrap();
        assert_eq!(listing.path, strip_windows_verbatim(&resolved));
        assert_eq!(listing.parent, resolved.parent().map(strip_windows_verbatim));
        assert_eq!(
            listing.dirs.iter().map(|entry| entry.name.as_str()).collect::<Vec<_>>(),
            ["Bravo", "alpha", "marker-file", "project", "z-last"]
        );
        for entry in &listing.dirs {
            assert_eq!(entry.path, strip_windows_verbatim(&resolved.join(&entry.name)));
            assert!(Path::new(&entry.path).is_absolute());
            assert_eq!(entry.has_ai_graph, entry.name == "project");
        }

        let hidden: DirListing = serde_json::from_value(
            client(&f).call("GET", &format!("{}&hidden=1", fs_endpoint(&browse)), None).unwrap(),
        )
        .unwrap();
        assert_eq!(
            hidden.dirs.iter().map(|entry| entry.name.as_str()).collect::<Vec<_>>(),
            [".secret", "Bravo", "alpha", "marker-file", "project", "z-last"]
        );
        for flag in ["0", "true"] {
            let visible: DirListing = serde_json::from_value(
                client(&f).call("GET", &format!("{}&hidden={flag}", fs_endpoint(&browse)), None).unwrap(),
            )
            .unwrap();
            assert_eq!(visible, listing, "only hidden=1 reveals dot directories");
        }
    }

    #[test]
    fn fs_list_caps_after_sorting_and_applying_the_hidden_filter() {
        let f = fixture();
        let browse = f.dir.join("many");
        std::fs::create_dir(&browse).unwrap();
        for i in (0..205).rev() {
            std::fs::create_dir(browse.join(format!("dir-{i:03}"))).unwrap();
        }
        std::fs::create_dir(browse.join(".hidden-dir")).unwrap();
        std::fs::write(browse.join("000-file"), b"ignored").unwrap();
        let endpoint = fs_endpoint(&browse);
        let visible: DirListing = serde_json::from_value(client(&f).call("GET", &endpoint, None).unwrap()).unwrap();
        assert_eq!(visible.dirs.len(), 200);
        assert_eq!(
            visible.dirs.iter().map(|entry| entry.name.clone()).collect::<Vec<_>>(),
            (0..200).map(|i| format!("dir-{i:03}")).collect::<Vec<_>>()
        );
        let hidden: DirListing =
            serde_json::from_value(client(&f).call("GET", &format!("{endpoint}&hidden=1"), None).unwrap()).unwrap();
        assert_eq!(hidden.dirs.len(), 200);
        assert_eq!(hidden.dirs.first().unwrap().name, ".hidden-dir");
        assert_eq!(hidden.dirs.last().unwrap().name, "dir-198");
    }

    #[test]
    fn fs_list_authenticates_before_access_and_reports_missing_or_file_paths() {
        let f = fixture();
        let missing = fs_endpoint(&f.dir.join("missing"));
        for token in [String::new(), "wrong-token".into()] {
            let anonymous = test_client(f.server.port(), token);
            let (code, body) = anonymous.request_raw("GET", &missing, None).unwrap();
            assert_eq!(code, 401);
            assert_eq!(serde_json::from_str::<Value>(&body).unwrap(), json!({ "error": "unauthorized" }));
        }
        let (code, body) = client(&f).request_raw("GET", &missing, None).unwrap();
        assert_eq!(code, 404);
        assert!(serde_json::from_str::<Value>(&body).unwrap()["error"].as_str().unwrap().contains("missing"));
        let file = f.dir.join("file");
        std::fs::write(&file, b"file").unwrap();
        let (code, body) = client(&f).request_raw("GET", &fs_endpoint(&file), None).unwrap();
        assert_eq!(code, 400);
        assert!(serde_json::from_str::<Value>(&body).unwrap()["error"].is_string());

        let query_auth = format!("{}&token={}", fs_endpoint(&f.dir), f.server.token());
        let anonymous = test_client(f.server.port(), String::new());
        assert_eq!(anonymous.request_raw("GET", &query_auth, None).unwrap().0, 401);
    }

    #[test]
    fn fs_list_client_roundtrips_unicode_reserved_characters_and_resolved_paths() {
        let f = fixture();
        let browse = f.dir.join("한글 space & # + %");
        let child = browse.join("sub & = # + % 한글");
        std::fs::create_dir_all(child.join(".ai-graph")).unwrap();
        let backend = connect(&f, "filesystem");
        let input = browse.join(".").to_string_lossy().into_owned();
        let listing = backend.list_dir(Some(&input), false).unwrap();
        assert_eq!(
            listing,
            DirListing {
                path: strip_windows_verbatim(&browse.canonicalize().unwrap()),
                parent: browse.canonicalize().unwrap().parent().map(strip_windows_verbatim),
                dirs: vec![DirEntry {
                    name: "sub & = # + % 한글".into(),
                    path: strip_windows_verbatim(&child.canonicalize().unwrap()),
                    has_ai_graph: true,
                }],
            }
        );
        assert_eq!(backend.list_dir(Some(&listing.path), false).unwrap(), listing);
        let entered = backend.list_dir(Some(&listing.dirs[0].path), false).unwrap();
        assert_eq!(entered.parent.as_deref(), Some(listing.path.as_str()));
        assert!(entered.dirs.is_empty(), "the .ai-graph marker remains hidden by default");
        let entered_hidden = backend.list_dir(Some(&listing.dirs[0].path), true).unwrap();
        assert!(entered_hidden.dirs.iter().any(|d| d.name == ".ai-graph"));
    }

    #[test]
    fn fs_mkdir_creates_one_child_or_a_whole_path_and_rejects_bad_names() {
        let f = fixture();
        let backend = connect(&f, "filesystem");
        let parent = strip_windows_verbatim(&f.dir.canonicalize().unwrap());

        let made = backend.make_dir(&parent, "새 프로젝트 & #").unwrap();
        assert_eq!(made, strip_windows_verbatim(&f.dir.join("새 프로젝트 & #").canonicalize().unwrap()));
        assert!(backend.list_dir(Some(&parent), false).unwrap().dirs.iter().any(|d| d.path == made));
        // A second create of the same child is a conflict, not a silent success.
        let (code, _) = client(&f)
            .request_raw("POST", "/api/fs/mkdir", Some(&json!({ "parent": parent, "name": "새 프로젝트 & #" })))
            .unwrap();
        assert_eq!(code, 409);

        for bad in ["", "  ", ".", "..", "a/b", "a\\b", "a:b", "tab\tname"] {
            let (code, _) = client(&f)
                .request_raw("POST", "/api/fs/mkdir", Some(&json!({ "parent": parent, "name": bad })))
                .unwrap();
            assert_eq!(code, 400, "name {bad:?} must be rejected");
        }
        let missing_parent = strip_windows_verbatim(&f.dir.join("nope"));
        let (code, _) = client(&f)
            .request_raw("POST", "/api/fs/mkdir", Some(&json!({ "parent": missing_parent, "name": "x" })))
            .unwrap();
        assert_eq!(code, 404);

        let deep = f.dir.join("a").join("b").join("c");
        let made_all = backend.make_dir_all(&deep.to_string_lossy()).unwrap();
        assert_eq!(made_all, strip_windows_verbatim(&deep.canonicalize().unwrap()));
        // Creating an existing directory path again is fine.
        assert_eq!(backend.make_dir_all(&deep.to_string_lossy()).unwrap(), made_all);
        let (code, _) =
            client(&f).request_raw("POST", "/api/fs/mkdir", Some(&json!({ "path": "relative/dir" }))).unwrap();
        assert_eq!(code, 400);

        let anonymous = test_client(f.server.port(), String::new());
        let (code, _) = anonymous
            .request_raw("POST", "/api/fs/mkdir", Some(&json!({ "parent": parent, "name": "sneaky" })))
            .unwrap();
        assert_eq!(code, 401);
        assert!(!f.dir.join("sneaky").exists());
    }

    #[test]
    fn fs_list_uses_the_backend_home_and_returns_no_parent_for_roots() {
        let f = fixture();
        let backend = connect(&f, "filesystem");
        #[cfg(windows)]
        let home = std::env::var_os("USERPROFILE");
        #[cfg(not(windows))]
        let home = std::env::var_os("HOME");
        // Read the real process environment without changing it, so parallel tests stay safe.
        if let Some(home) = home.filter(|home| !home.is_empty()) {
            let requested = PathBuf::from(home);
            match requested.canonicalize().and_then(|path| std::fs::read_dir(&path).map(|_| path)) {
                Ok(home) => {
                    let expected = strip_windows_verbatim(&home);
                    assert_eq!(backend.list_dir(None, false).unwrap().path, expected);
                    assert_eq!(backend.list_dir(Some(""), false).unwrap().path, expected);
                }
                Err(_) => {
                    assert!(backend.list_dir(None, false).is_err());
                    assert!(backend.list_dir(Some(""), false).is_err());
                }
            }
        } else {
            assert_eq!(client(&f).request_raw("GET", "/api/fs/list", None).unwrap().0, 500);
            assert_eq!(client(&f).request_raw("GET", "/api/fs/list?path=", None).unwrap().0, 500);
        }
        let resolved = f.dir.canonicalize().unwrap();
        let root = resolved.ancestors().last().unwrap().to_string_lossy().into_owned();
        let listing = backend.list_dir(Some(&root), false).unwrap();
        assert!(listing.parent.is_none());
        assert!(Path::new(&listing.path).is_absolute());
    }

    #[test]
    fn the_running_limit_is_a_setting_that_older_clients_leave_alone() {
        let f = fixture();
        let c = client(&f);
        assert_eq!(f.hub.settings().max_running, Default::default(), "off by default");
        let got = c.call("PUT", "/api/settings", Some(&json!({ "max_running": { "claude": 2 } }))).unwrap();
        assert_eq!(got["max_running"]["claude"], 2);
        c.call("PUT", "/api/settings", Some(&json!({ "auto_resume": true }))).unwrap();
        let s = f.hub.settings();
        assert!(s.auto_resume && s.max_running.claude == Some(2) && s.max_running.codex.is_none());
        c.call("PUT", "/api/settings", Some(&json!({ "max_running": {} }))).unwrap();
        assert_eq!(f.hub.settings().max_running.claude, None);
        assert!(c.call("PUT", "/api/settings", Some(&json!([]))).is_err());
    }

    #[test]
    fn a_waiting_poll_answers_at_once_on_a_change_and_when_its_graph_goes_away() {
        let f = fixture();
        let id = f.hub.active().unwrap().id.clone();
        let path = format!("/api/g/{id}/mirror");
        let poll = || {
            let (c, path) = (client(&f), path.clone());
            let body = json!({ "version": f.rt.version(), "wait_ms": 25_000 });
            let t = std::thread::spawn(move || c.call("POST", &path, Some(&body)));
            // Time for the poll to reach the backend and start waiting, also on a busy machine.
            std::thread::sleep(Duration::from_secs(1));
            assert!(!t.is_finished(), "nothing new yet");
            t
        };
        let start = std::time::Instant::now();
        let waiting = poll();
        f.rt.reset_usage();
        assert_eq!(waiting.join().unwrap().unwrap()["version"], f.rt.version());
        let waiting = poll();
        client(&f).call("POST", "/api/store/delete_graph", Some(&json!({ "id": id }))).unwrap();
        waiting.join().unwrap().unwrap();
        assert!(start.elapsed() < Duration::from_secs(20), "didn't wait for the 25 s timeout");
        assert!(client(&f).call("POST", &path, Some(&json!({ "wait_ms": 0 }))).is_err());
    }

    #[test]
    fn a_stopping_backend_refuses_new_polls_instead_of_answering_in_a_loop() {
        let f = fixture();
        f.rt.suspend();
        let body = json!({ "version": f.rt.version(), "wait_ms": 8000 });
        let e =
            client(&f).call("POST", &format!("/api/g/{}/mirror", f.hub.active().unwrap().id), Some(&body)).unwrap_err();
        assert_eq!(e.downcast_ref::<RemoteApiError>().map(|e| e.status), Some(503));
    }

    /// A client from before batches reads the state of a daemon that is running one.
    #[test]
    fn a_batched_inbox_reaches_older_clients_as_separate_replies() {
        #[derive(Debug, PartialEq, serde::Deserialize)]
        enum OldItem {
            Request(u64),
            Reply { child: u64, from: u64, content: String, error: bool },
        }
        let f = fixture();
        f.rt.lock().paused = true;
        let gid = f.hub.active().unwrap().id.clone();
        let batch = |children: [u64; 2]| -> InboxItem {
            let reply = |c: u64| json!({ "child": c, "from": 1, "content": format!("answer {c}"), "error": c == 8 });
            serde_json::from_value(json!({ "Replies": children.map(reply) })).unwrap()
        };
        let running = batch([5, 6]);
        {
            let mut s = f.rt.lock();
            let n = s.nodes.get_mut(&f.node).unwrap();
            n.current = Some(running.clone());
            n.inbox = [batch([7, 8]), InboxItem::Request(9)].into();
        }
        let old = |child: u64| OldItem::Reply { child, from: 1, content: format!("answer {child}"), error: child == 8 };
        let c = client(&f);
        let state = c.call("GET", "/api/state", None).unwrap();
        let mirror = c.call("POST", &format!("/api/g/{gid}/mirror"), Some(&json!({}))).unwrap();
        for v in [state, mirror] {
            let n = v["nodes"].as_array().unwrap().iter().find(|n| n["id"] == f.node).unwrap();
            let inbox: Vec<OldItem> = serde_json::from_value(n["inbox"].clone()).unwrap();
            assert_eq!(inbox, [old(7), old(8), OldItem::Request(9)]);
            let current: Option<OldItem> = serde_json::from_value(n["current"].clone()).unwrap();
            assert_eq!(current, Some(old(5)));
            assert_eq!(n["queued"], 3);
        }
        f.rt.lock().nodes.get_mut(&f.node).unwrap().notices =
            serde_json::from_value(json!([{ "from": "boss", "content": "fyi" }])).unwrap();
        nudge(&f.rt);
        // A current client still sees the whole batch being worked on.
        let mirror = AgentRuntime::attach(client(&f), &gid).unwrap();
        assert!(wait_for(|| mirror.lock().nodes[&f.node].current.as_ref() == Some(&running)));
        assert!(wait_for(|| mirror.lock().nodes[&f.node].notices.len() == 1));
        mirror.shutdown();
    }

    #[test]
    fn receipts_retry_cancel_and_live_fields_roundtrip_through_mirror() {
        use crate::runtime::{InboxItem, LogEntry, RequestStatus};
        let f = fixture();
        f.rt.lock().paused = true;
        let gid = f.hub.active().unwrap().id.clone();
        let mirror = AgentRuntime::attach(client(&f), &gid).unwrap();
        let first = mirror.user_message(f.node, "first".into()).unwrap();
        assert!(first.queued);
        let second = mirror.user_message(f.node, "second".into()).unwrap();
        mirror.cancel_queued(second.request_id).unwrap();
        assert!(wait_for(|| {
            let s = mirror.lock();
            s.requests.get(&second.request_id).is_some_and(|r| r.status == RequestStatus::Cancelled)
                && s.nodes[&f.node].inbox.len() == 1
                && s.nodes[&f.node].queued() == 1
        }));
        f.rt.stop_node(f.node);
        let retried = mirror.retry_request(first.request_id).unwrap();
        assert_ne!(retried.request_id, first.request_id);
        let entry = LogEntry {
            seq: 500,
            time: "12:00:00".into(),
            ms: 1_712_345_678_901,
            sent_time: None,
            kind: LogKind::Assistant,
            text: "kept".into(),
            req_id: Some(7),
            peer: Some("boss".into()),
            tool_name: Some("Bash".into()),
            call_id: Some("call-1".into()),
            note: Some("List the files".into()),
            turn_id: Some(3),
            turn_req: Some(2),
            usage: Some(crate::runtime::Usage { input_tokens: 5, ..Default::default() }),
            details: Some("before\n---\nafter".into()),
            graph_edit: Some(9),
            graph_edit_kind: Some(crate::runtime::GraphEditLine::Changed),
            joined: true,
        };
        {
            let mut s = f.rt.lock();
            let n = s.nodes.get_mut(&f.node).unwrap();
            n.dropped_entries = 500;
            n.log = vec![entry.clone()];
            n.draft = Some(LogEntry { seq: 501, text: "streamed draft".into(), ..entry });
            n.current = Some(InboxItem::Request(first.request_id));
        }
        nudge(&f.rt);
        assert!(wait_for(|| {
            let s = mirror.lock();
            let n = &s.nodes[&f.node];
            n.dropped_entries == 500
                && n.current == Some(InboxItem::Request(first.request_id))
                && n.draft.as_ref().is_some_and(|d| d.text == "streamed draft")
                && n.log.len() == 1
                && n.log[0].seq == 500
                && n.log[0].ms == 1_712_345_678_901
                && n.log[0].req_id == Some(7)
                && n.log[0].peer.as_deref() == Some("boss")
                && n.log[0].tool_name.as_deref() == Some("Bash")
                && n.log[0].call_id.as_deref() == Some("call-1")
                && n.log[0].note.as_deref() == Some("List the files")
                && n.log[0].turn_id == Some(3)
                && n.log[0].turn_req == Some(2)
                && n.log[0].usage.is_some_and(|u| u.input_tokens == 5)
                && n.log[0].details.as_deref() == Some("before\n---\nafter")
                && n.log[0].graph_edit == Some(9)
                && n.log[0].graph_edit_kind == Some(crate::runtime::GraphEditLine::Changed)
                && n.draft.as_ref().is_some_and(|d| d.ms == 1_712_345_678_901)
        }));
        f.rt.set_archived(f.node, true);
        let error = client(&f).send_message(f.node, "rejected").unwrap_err();
        let api = error.downcast_ref::<RemoteApiError>().unwrap();
        assert_eq!(api.status, 409);
        assert_eq!(api.message, "보관한 에이전트예요. 먼저 복원해 주세요");
        assert_eq!(
            mirror.user_message(f.node, "rejected".into()).unwrap_err().to_string(),
            "보관한 에이전트예요. 먼저 복원해 주세요"
        );
        assert_eq!(
            mirror.user_message(999, "missing".into()).unwrap_err().to_string(),
            "대상 에이전트가 없어요 (#999)"
        );
        assert_eq!(mirror.binding().unwrap().last_error().unwrap(), "대상 에이전트가 없어요 (#999)");
        mirror.shutdown();
        let health: crate::runtime::health::HealthReport =
            serde_json::from_value(client(&f).call("GET", "/api/health", None).unwrap()).unwrap();
        assert_eq!(health.runtimes.len(), 3);
        assert!(health.workdirs.iter().any(|w| w.node_id == f.node));
    }

    #[test]
    fn older_log_pages_are_available_over_http_and_the_mirror_reader() {
        let f = fixture();
        let gid = f.hub.active().unwrap().id.clone();
        let client = client(&f);
        let mut seqs = Vec::new();
        for index in 0..5 {
            {
                let mut s = f.rt.lock();
                let node = s.nodes.get_mut(&f.node).unwrap();
                node.push_log(crate::runtime::LogKind::System, format!("older line {index}"));
                seqs.push(node.log.last().unwrap().seq);
            }
            if index == 2 {
                f.hub.save_changed();
            }
        }
        let endpoint = format!("/api/g/{gid}/node/{}/full_log", f.node);
        let page =
            client.call("GET", &format!("{endpoint}?before={}&limit=2&since={}", seqs[3], seqs[4] + 1), None).unwrap();
        let got: Vec<_> =
            page["entries"].as_array().unwrap().iter().map(|entry| entry["seq"].as_u64().unwrap()).collect();
        assert_eq!(got, vec![seqs[1], seqs[2]]);
        assert!(page["older"].is_u64());
        for limit in ["0", "abc"] {
            assert_eq!(
                client.request_raw("GET", &format!("{endpoint}?before={}&limit={limit}", seqs[3]), None).unwrap().0,
                400
            );
        }
        let mirror = AgentRuntime::attach(client, &gid).unwrap();
        let page = mirror.fetch_older_log(f.node, seqs[3], 2).unwrap();
        assert_eq!(page.entries.iter().map(|entry| entry.seq).collect::<Vec<_>>(), vec![seqs[1], seqs[2]]);
        assert!(page.older.is_some());
        assert_eq!(mirror.fetch_older_log(u64::MAX, seqs[3], 2).unwrap_err(), "unknown node");
        mirror.shutdown();
    }

    #[test]
    fn an_edit_of_a_waiting_request_goes_through_the_mirror() {
        let f = fixture();
        f.rt.lock().paused = true;
        let gid = f.hub.active().unwrap().id.clone();
        let mirror = AgentRuntime::attach(client(&f), &gid).unwrap();
        let first = mirror.user_message(f.node, "first".into()).unwrap().request_id;
        let second = mirror.user_message(f.node, "second".into()).unwrap().request_id;
        let sent = |rt: &AgentRuntime| -> Vec<String> {
            let s = rt.lock();
            s.nodes[&f.node].log.iter().filter(|e| e.kind == LogKind::UserIn).map(|e| e.text.clone()).collect()
        };
        assert!(wait_for(|| sent(&mirror) == ["first", "second"]));
        f.hub.save_changed(); // the log file has the old text from here on
        mirror.edit_queued(first, "first, better".into()).unwrap();
        // The client had the old text already; it goes away there too.
        assert!(wait_for(|| sent(&mirror) == ["second", "first, better"]));
        assert_eq!(sent(&f.rt), ["second", "first, better"]);
        assert_eq!(mirror.lock().requests[&first].content, "first, better");
        use crate::runtime::InboxItem::Request;
        assert_eq!(mirror.lock().nodes[&f.node].inbox, [Request(first), Request(second)]);
        let (full, _) = mirror.fetch_full_log(f.node).unwrap();
        assert!(!full.iter().any(|e| e.text == "first"));

        {
            let mut state = f.rt.lock();
            state.nodes.get_mut(&f.node).unwrap().resumed = true;
            let request = state.requests.get_mut(&first).unwrap();
            request.started_ms = Some(request.created_ms);
        }
        let error = mirror.edit_queued(first, "too late".into()).unwrap_err().to_string();
        assert_eq!(error, "이미 시작한 요청은 중지 버튼을 사용해 주세요");
        assert!(mirror.edit_queued(second, " ".into()).is_err());
        mirror.shutdown();
    }

    #[test]
    fn a_call_an_older_backend_does_not_know_gets_a_readable_error() {
        let f = fixture();
        let gid = f.hub.active().unwrap().id.clone();
        let mirror = AgentRuntime::attach(client(&f), &gid).unwrap();
        let error = mirror.binding().unwrap().post_result("/request/1/not_a_route", json!({})).unwrap_err();
        assert!(error.to_string().contains("오래된 버전"), "{error}");
        mirror.shutdown();
    }

    #[test]
    fn mirror_resets_after_clear_even_with_an_empty_or_repopulated_log() {
        let f = fixture();
        f.rt.lock().paused = true;
        f.rt.user_message(f.node, "old".into()).unwrap();
        let gid = f.hub.active().unwrap().id.clone();
        let mirror = AgentRuntime::attach(client(&f), &gid).unwrap();
        let old_cursor = mirror.lock().nodes[&f.node].log_next_seq();
        let mut cursors = serde_json::Map::new();
        cursors.insert(f.node.to_string(), json!(old_cursor));
        let body = json!({"logs": cursors});
        mirror.clear_log(f.node);
        mirror.wait_sent();
        let cleared_cursor = f.rt.lock().nodes[&f.node].log_next_seq();
        assert!(cleared_cursor > old_cursor);
        let response = mirror_json(&f.rt, &body);
        let node = response["nodes"].as_array().unwrap().iter().find(|n| n["id"] == f.node).unwrap();
        assert_eq!(node["reset"], true);
        assert_eq!(node["next_seq"], cleared_cursor);
        assert!(wait_for(|| {
            let s = mirror.lock();
            s.nodes[&f.node].log.is_empty() && s.nodes[&f.node].log_next_seq() == cleared_cursor
        }));
        f.rt.user_message(f.node, "replacement".into()).unwrap();
        let response = mirror_json(&f.rt, &body);
        let node = response["nodes"].as_array().unwrap().iter().find(|n| n["id"] == f.node).unwrap();
        assert_eq!(node["reset"], true);
        assert_eq!(node["log"][0]["seq"], cleared_cursor);
        assert!(wait_for(|| {
            let s = mirror.lock();
            let n = &s.nodes[&f.node];
            n.log.len() == 1 && n.log[0].text == "replacement" && n.log[0].seq == cleared_cursor
        }));
        mirror.shutdown();
    }

    #[test]
    fn mirror_can_move_nodes_in_a_legacy_graph_with_duplicate_names() {
        let f = fixture();
        f.rt.lock().paused = true;
        let mut graph = f.rt.lock().graph.clone();
        let duplicate = graph.add_agent(Runtime::ClaudeCli, 0., 0.);
        graph.node_mut(duplicate).unwrap().name = "boss".into();
        f.rt.sync_graph(&graph);
        let gid = f.hub.active().unwrap().id.clone();
        let mirror = AgentRuntime::attach(client(&f), &gid).unwrap();
        let mut edited = mirror.lock().graph.clone();
        let mut rev = mirror.lock().graph_rev;
        edited.node_mut(f.node).unwrap().x = 234.;
        mirror.sync_editor(&mut edited, &mut rev);
        mirror.wait_sent();
        assert!(mirror.binding().unwrap().last_error().is_none());
        assert_eq!(f.rt.lock().graph.node(f.node).unwrap().x, 234.);
        mirror.shutdown();
    }

    fn wait_for(cond: impl Fn() -> bool) -> bool {
        let start = Instant::now();
        while start.elapsed() < TEST_TIMEOUT {
            if cond() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        false
    }

    /// Appends `count` entries of about `bytes` bytes each to a node's log.
    fn fill_log(f: &Fixture, node: u64, count: usize, bytes: usize) {
        let mut s = f.rt.lock();
        let n = s.nodes.get_mut(&node).unwrap();
        for i in 0..count {
            n.push_log(LogKind::Assistant, format!("{i:06} {}", "x".repeat(bytes)));
        }
    }

    fn mirror(f: &Fixture, body: Value) -> Value {
        let gid = f.hub.active().unwrap().id.clone();
        client(f).call("POST", &format!("/api/g/{gid}/mirror"), Some(&body)).unwrap()
    }

    fn node_of(v: &Value, id: u64) -> &Value {
        v["nodes"].as_array().unwrap().iter().find(|n| n["id"] == id).unwrap()
    }

    fn seqs(node: &Value) -> Vec<u64> {
        node["log"].as_array().unwrap().iter().map(|e| e["seq"].as_u64().unwrap()).collect()
    }

    fn wire_len(v: &Value) -> usize {
        serde_json::to_vec(v).unwrap().len()
    }

    /// Four agents with 16 MiB of log between them, as one real graph had.
    fn fixture_with_a_huge_log() -> (Fixture, Vec<u64>) {
        let (f, others) = fixture_with_nodes(3);
        let ids: Vec<u64> = std::iter::once(f.node).chain(others).collect();
        for &id in &ids {
            fill_log(&f, id, crate::runtime::MAX_LOG_ENTRIES + 100, 4000);
        }
        (f, ids)
    }

    #[test]
    fn a_graph_with_more_log_than_a_client_takes_still_opens_on_every_kind_of_first_poll() {
        let (f, ids) = fixture_with_a_huge_log();
        let backend_len = f.rt.lock().nodes[&f.node].log.len();
        let all_zero: serde_json::Map<String, Value> = ids.iter().map(|id| (id.to_string(), json!(0))).collect();
        for body in [
            json!({}),
            json!({ "logs": { ids[0].to_string(): 3, ids[1].to_string(): 99_999_999 } }),
            json!({ "version": 0, "wait_ms": 0, "logs": all_zero }),
        ] {
            let v = mirror(&f, body);
            assert!(wire_len(&v) < 8 * 1024 * 1024, "{} bytes", wire_len(&v));
            for &id in &ids {
                let node = node_of(&v, id);
                let next = node["next_seq"].as_u64().unwrap();
                assert_eq!(node["reset"], true);
                assert_eq!(seqs(node).last(), Some(&(next - 1)), "the newest entry is always there");
                assert!(node["omitted_older"].as_u64().unwrap() > 0, "the rest is said to exist");
                let on_backend = f.rt.lock().nodes[&id].dropped_entries;
                assert_eq!(node["dropped_entries"], on_backend, "the backend's own count, nothing more");
            }
        }
        // The full log is still on the backend.
        assert_eq!(f.rt.lock().nodes[&f.node].log.len(), backend_len, "asking does not change the backend's log");
    }

    /// Request 597: opening asks for less, and a poll brings only the requests that changed.
    #[test]
    fn a_client_gets_less_log_when_it_asks_and_only_the_requests_it_lacks() {
        let (f, ids) = fixture_with_a_huge_log();
        for id in 901..=903 {
            let r = crate::runtime::Request { id, content: format!("{id} {}", "x".repeat(5000)), ..Default::default() };
            f.rt.lock().requests.insert(id, r);
        }
        let old = mirror(&f, json!({ "wait_ms": 0 }));
        assert!(old.get("requests_same").is_none() && old.get("request_tags").is_none(), "an older app sees no change");
        let all = old["requests"].as_array().unwrap().len();

        let first = mirror(&f, json!({ "wait_ms": 0, "log_bytes": 1 << 20, "requests_have": {} }));
        assert!(wire_len(&old) > 4_000_000 && wire_len(&first) < 1_500_000, "{} {}", wire_len(&old), wire_len(&first));
        for &id in &ids {
            assert!(
                !seqs(node_of(&first, id)).is_empty() && node_of(&first, id)["omitted_older"].as_u64().unwrap() > 0
            );
        }
        assert_eq!(first["requests"], old["requests"]);
        assert_eq!(first["request_tags"].as_object().unwrap().len(), all);

        let ask = |have: &Value| mirror(&f, json!({ "wait_ms": 0, "requests_have": have }));
        let same = ask(&first["request_tags"]);
        assert_eq!(same["requests"], json!([]));
        assert_eq!(same["requests_same"].as_array().unwrap().len(), all);
        f.rt.lock().requests.get_mut(&902).unwrap().reply = Some("done".into());
        f.rt.lock().requests.remove(&901);
        let next = ask(&first["request_tags"]);
        assert_eq!(next["requests"].as_array().unwrap().len(), 1);
        assert_eq!(next["requests"][0]["reply"], "done");
        assert!(!next["requests_same"].as_array().unwrap().contains(&json!(901)), "pruned");
        assert_ne!(next["request_tags"]["902"], first["request_tags"]["902"]);

        // A mirror follows all of it.
        let mirror = AgentRuntime::attach(client(&f), &f.hub.active().unwrap().id).unwrap();
        f.rt.lock().requests.get_mut(&903).unwrap().reply = Some("later".into());
        f.rt.bump();
        let deadline = Instant::now() + TEST_TIMEOUT;
        while mirror.lock().requests[&903].reply.is_none() {
            assert!(Instant::now() < deadline, "the change came");
            std::thread::sleep(Duration::from_millis(20));
        }
        let s = mirror.lock();
        assert!(s.requests[&902].content.starts_with("902 ") && s.requests[&902].reply.as_deref() == Some("done"));
        assert!(!s.requests.contains_key(&901));
        drop(s);
        mirror.shutdown();
    }

    #[test]
    fn a_noisy_node_does_not_push_out_the_newest_entries_of_the_quiet_ones() {
        let (f, others) = fixture_with_nodes(2);
        fill_log(&f, f.node, crate::runtime::MAX_LOG_ENTRIES, 8000);
        fill_log(&f, others[0], 12, 100);
        fill_log(&f, others[1], 300, 1000);
        let v = mirror(&f, json!({}));
        assert_eq!(seqs(node_of(&v, others[0])).len(), 12, "a quiet node is sent whole");
        assert!(node_of(&v, others[0]).get("omitted_older").is_none());
        assert_eq!(seqs(node_of(&v, others[1])).len(), 300);
        let noisy = node_of(&v, f.node);
        assert!(noisy["omitted_older"].as_u64().unwrap() > 0);
        assert_eq!(seqs(noisy).last(), Some(&(crate::runtime::MAX_LOG_ENTRIES as u64 - 1)));
        assert!(wire_len(&v) < 6 * 1024 * 1024);
    }

    #[test]
    fn one_enormous_entry_is_cut_on_the_wire_and_the_answer_stays_small() {
        let f = fixture();
        fill_log(&f, f.node, 3, 10);
        f.rt.lock().nodes.get_mut(&f.node).unwrap().push_log(LogKind::ToolResult, "한".repeat(2_000_000));
        let v = mirror(&f, json!({}));
        let node = node_of(&v, f.node);
        let last = node["log"].as_array().unwrap().last().unwrap();
        assert!(last["text"].as_str().unwrap().len() < 300_000);
        assert!(last["text"].as_str().unwrap().contains("바이트 생략"));
        assert!(wire_len(&v) < 1_000_000);
        let kept = f.rt.lock().nodes[&f.node].log.last().unwrap().text.chars().count();
        assert_eq!(kept, 2_000_000, "the backend keeps it all");
    }

    #[test]
    fn a_client_that_fell_behind_is_caught_up_in_pieces_without_gaps_or_repeats_and_never_made_to_wait() {
        let (f, ids) = fixture_with_a_huge_log();
        let id = ids[0];
        // Starts level with the backend, then the node writes far more than one answer holds.
        let mut have = f.rt.lock().nodes[&id].log_next_seq();
        fill_log(&f, id, 1500, 6000);
        let end = f.rt.lock().nodes[&id].log_next_seq();
        let mut got = Vec::new();
        let mut answers = 0;
        while have < end {
            let started = Instant::now();
            let version = f.rt.version();
            let v = mirror(&f, json!({ "version": version, "wait_ms": 25_000, "logs": { id.to_string(): have } }));
            // Waiting would take the whole 25 s; building a big answer on a busy machine takes
            // some seconds, never that.
            assert!(started.elapsed() < Duration::from_secs(20), "waited although more was pending");
            assert!(wire_len(&v) < 8 * 1024 * 1024);
            let node = node_of(&v, id);
            assert_eq!(node["reset"], false);
            got.extend(seqs(node));
            let next = node["next_seq"].as_u64().unwrap();
            assert!(next > have, "every answer moves on");
            have = next;
            answers += 1;
        }
        assert!(answers > 1, "it did not fit in one answer");
        assert_eq!(got, (end - 1500..end).collect::<Vec<u64>>());
    }

    /// What a client from before the limit does: it replaces its log on `reset` and goes on from
    /// `next_seq`. Several of its polls are all the same code as that client's.
    #[test]
    fn an_old_client_opens_the_graph_and_follows_it_on_without_gaps_or_repeated_messages() {
        let (f, ids) = fixture_with_a_huge_log();
        let id = ids[1];
        {
            // The same message twice under one request, the older copy far back.
            let mut s = f.rt.lock();
            let n = s.nodes.get_mut(&id).unwrap();
            let old_seq = n.log.first().unwrap().seq + 3;
            n.log[3].kind = LogKind::UserIn;
            n.log[3].req_id = Some(7);
            let seq = n.log_next_seq();
            let mut again = n.log[3].clone();
            again.seq = seq;
            n.log.push(again);
            assert!(old_seq < seq);
        }
        let gid = f.hub.active().unwrap().id.clone();
        let mirror = AgentRuntime::attach(client(&f), &gid).unwrap();
        let log_of = |id: u64| mirror.lock().nodes[&id].log.clone();
        assert!(wait_for(|| mirror.lock().nodes.get(&id).is_some_and(|n| !n.log.is_empty())));
        let first = log_of(id);
        let sent_again = |log: &[crate::runtime::LogEntry]| log.iter().filter(|e| e.req_id == Some(7)).count();
        assert_eq!(sent_again(&first), 1, "once, not twice");
        let on_backend = f.rt.lock().nodes[&id].dropped_entries;
        assert_eq!(mirror.lock().nodes[&id].dropped_entries, on_backend, "the backend's own count, nothing more");
        // More arrives while connected, a lot of it: the client reads it all in order.
        let before = f.rt.lock().nodes[&id].log_next_seq();
        fill_log(&f, id, 1200, 6000);
        {
            let mut s = f.rt.lock();
            let n = s.nodes.get_mut(&id).unwrap();
            let seq = n.log_next_seq();
            let mut again = n.log.last().unwrap().clone();
            (again.seq, again.kind, again.req_id) = (seq, LogKind::UserIn, Some(7));
            n.log.push(again);
        }
        let end = f.rt.lock().nodes[&id].log_next_seq();
        let deadline = Instant::now() + TEST_TIMEOUT;
        while mirror.lock().nodes[&id].log.last().map(|e| e.seq) != Some(end - 1) {
            assert!(Instant::now() < deadline, "the client never got to the end");
            std::thread::sleep(Duration::from_millis(50));
        }
        let log = log_of(id);
        assert_eq!(sent_again(&log), 1, "only the newest copy shows");
        let ordered: Vec<u64> = log.iter().map(|e| e.seq).collect();
        assert!(ordered.windows(2).all(|w| w[0] < w[1]), "in order, no repeats");
        // Nothing between what it had and the end is missing.
        let tail: Vec<u64> = ordered.iter().copied().filter(|&s| s >= before).collect();
        assert_eq!(tail, (before..end).collect::<Vec<u64>>());
        mirror.shutdown();
    }

    #[test]
    fn something_big_outside_the_logs_is_counted_against_the_logs_share() {
        let f = fixture();
        fill_log(&f, f.node, 600, 8000);
        {
            let mut s = f.rt.lock();
            let big = "y".repeat(12_000_000);
            s.graph.node_mut(f.node).unwrap().system_prompt = big;
        }
        let v = mirror(&f, json!({}));
        assert!(wire_len(&v) < 14 * 1024 * 1024, "{}", wire_len(&v));
        assert!(!seqs(node_of(&v, f.node)).is_empty());
    }

    #[test]
    fn reserved_ids_are_on_disk_before_the_answer_and_never_given_twice() {
        let f = fixture();
        let gid = f.hub.active().unwrap().id.clone();
        let c = client(&f);
        let first = c.call("POST", &format!("/api/g/{gid}/reserve_ids"), Some(&json!({}))).unwrap();
        let (start, count) = (first["start"].as_u64().unwrap(), first["count"].as_u64().unwrap());
        assert_eq!(count, 100);
        // As a backend killed right now would find it.
        let saved = f.hub.store.load_state(&gid).unwrap();
        assert!(saved.graph.next_id() >= start + count, "{} {start}", saved.graph.next_id());
        let second = c.call("POST", &format!("/api/g/{gid}/reserve_ids"), Some(&json!({}))).unwrap();
        assert!(second["start"].as_u64().unwrap() >= start + count);
    }

    #[test]
    fn saves_over_http_keep_what_an_agent_changed_in_both_shapes_and_answer_each_diff() {
        use crate::graph_diff::GraphDiff;
        let f = fixture();
        let gid = f.hub.active().unwrap().id.clone();
        let c = client(&f);
        let put = |body: Value| c.call("PUT", &format!("/api/g/{gid}/graph"), Some(&body)).unwrap();
        let (known, seen) = {
            let s = f.rt.lock();
            (s.graph.clone(), s.graph_rev)
        };
        // An agent's change the editors know nothing of.
        f.rt.lock()
            .change_graph(crate::runtime::ChangeSource::agent(f.node), |g| {
                g.node_mut(f.node).unwrap().system_prompt = "from the agent".into();
                Ok::<_, ()>(())
            })
            .unwrap();
        // New shape.
        let mut moved = known.clone();
        moved.node_mut(f.node).unwrap().x = 31.0;
        let diff = GraphDiff::between(&known, &moved).unwrap();
        let out = put(json!({"changes": [{"save_id": "a-1", "diff": diff}]}));
        assert_eq!(out["results"][0]["ok"], true);
        assert_eq!(out["graph"]["nodes"][0]["x"], 31.0);
        assert_eq!(out["graph"]["nodes"][0]["system_prompt"], "from the agent");
        assert!(out["rev"].as_u64().unwrap() > seen);
        // The same save again is answered, not applied.
        let again = put(json!({"changes": [{"save_id": "a-1", "diff": diff}]}));
        assert_eq!(again["results"][0], out["results"][0]);
        // A refused diff doesn't stop the others.
        let mut bad = known.clone();
        bad.node_mut(f.node).unwrap().name = "  ".into();
        let bad = GraphDiff::between(&known, &bad).unwrap();
        let mut moved_again = known.clone();
        moved_again.node_mut(f.node).unwrap().y = 77.0;
        let ok = GraphDiff::between(&known, &moved_again).unwrap();
        let out = put(json!({"changes": [{"save_id": "b-1", "diff": bad}, {"save_id": "b-2", "diff": ok}]}));
        assert_eq!(out["results"][0]["ok"], false);
        assert_eq!(out["results"][1]["ok"], true);
        assert_eq!(out["graph"]["nodes"][0]["y"], 77.0);
        // Old shape: the whole graph and the revision it was based on.
        let mut old = known.clone();
        old.node_mut(f.node).unwrap().x = 5.0;
        let out = put(json!({"graph": old, "seen_rev": seen}));
        assert_eq!(out["graph"]["nodes"][0]["x"], 5.0);
        assert_eq!(out["graph"]["nodes"][0]["system_prompt"], "from the agent");
        assert!(out["graph_rev"].as_u64().unwrap() > seen);
        // A save that isn't one is refused.
        assert!(c.call("PUT", &format!("/api/g/{gid}/graph"), Some(&json!({"changes": "x"}))).is_err());
    }

    #[test]
    fn a_save_of_nearly_five_megabytes_is_applied_and_one_over_the_limit_is_refused() {
        use crate::graph_diff::GraphDiff;
        let f = fixture();
        let gid = f.hub.active().unwrap().id.clone();
        let c = client(&f);
        let known = f.rt.lock().graph.clone();
        let save = |size: usize, id: &str| {
            let mut after = known.clone();
            after.node_mut(f.node).unwrap().system_prompt = "p".repeat(size);
            let diff = GraphDiff::between(&known, &after).unwrap();
            c.call("PUT", &format!("/api/g/{gid}/graph"), Some(&json!({"changes": [{"save_id": id, "diff": diff}]})))
        };
        let out = save(4_500_000, "big").unwrap();
        assert_eq!(out["results"][0]["ok"], true);
        assert_eq!(out["graph"]["nodes"][0]["system_prompt"].as_str().unwrap().len(), 4_500_000);
        assert!(save(5_500_000, "too-big").is_err());
        assert_eq!(f.rt.lock().graph.node(f.node).unwrap().system_prompt.len(), 4_500_000);
    }

    #[test]
    fn generates_hex_token_and_helpers() {
        let f = fixture();
        let tok = f.server.token();
        assert_eq!(tok.len(), 64);
        assert!(tok.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(tok, random_token());
        let p = f.server.port();
        assert!(p > 0);
        assert_eq!(f.server.addr(), format!("127.0.0.1:{p}"));
        assert_eq!(f.server.ssh_command("me@box"), format!("ssh -N -L {p}:127.0.0.1:{p} me@box"));
        assert_eq!(f.server.web_url(), format!("http://127.0.0.1:{p}/?token={tok}"));
        assert_eq!(client(&f).web_url(), f.server.web_url());
    }

    #[test]
    fn ping_exposes_protocol_build_and_os_without_changing_legacy_fields() {
        let f = fixture();
        let ping = client(&f).call("GET", "/api/ping", None).unwrap();
        assert_eq!(ping["ok"], true);
        assert_eq!(ping["pid"], std::process::id());
        assert_eq!(ping["started_ms"], f.hub.started_ms);
        assert_eq!(ping["proto"], crate::daemon::PROTOCOL_VERSION);
        assert_eq!(ping["build_id"], crate::client::build_id());
        assert_eq!(ping["os"], std::env::consts::OS);

        let backend = connect(&f, "test remote");
        assert_eq!(backend.info.proto, ping["proto"].as_u64().unwrap() as u32);
        assert_eq!(backend.info.version, ping["build_id"].as_str().unwrap());
        assert_eq!(backend.remote_label.as_deref(), Some("test remote"));
    }

    #[test]
    fn rejects_missing_or_wrong_token() {
        let f = fixture();
        let none = test_client(f.server.port(), String::new());
        assert_eq!(none.request_raw("GET", "/api/state", None).unwrap().0, 401);
        let wrong = test_client(f.server.port(), "0".repeat(64));
        assert_eq!(wrong.request_raw("GET", "/api/state", None).unwrap().0, 401);
        assert!(wrong.fetch_state().is_err());
        assert_eq!(wrong.request_raw("POST", "/api/stop_all", Some(&json!({}))).unwrap().0, 401);
        // The right token in an API URL doesn't count; only the console page takes it there.
        for path in ["/api/ping", "/api/state", "/api/attachments/raw"] {
            let path = format!("{path}?token={}", f.server.token());
            assert_eq!(none.request_raw("GET", &path, None).unwrap().0, 401, "{path}");
        }
        let page = format!("/?token={}", f.server.token());
        assert_eq!(none.request_raw("GET", &page, None).unwrap().0, 200);
        assert_eq!(client(&f).request_raw("GET", "/api/ping", None).unwrap().0, 200);
    }

    #[test]
    fn state_message_log_and_stop_all() {
        let f = fixture();
        let c = client(&f);
        let state = c.fetch_state().unwrap();
        let nodes = state["nodes"].as_array().unwrap();
        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0]["name"], "boss");
        assert!(nodes[0]["status"].is_string());
        assert!(state["terminal"]["cwd"].is_string());
        assert!(state["version"].is_u64());

        c.send_message(f.node, "hello remote").unwrap();
        {
            let s = f.rt.lock();
            assert!(
                s.requests.values().any(|r| r.from == Party::User && r.to == f.node && r.content == "hello remote")
            );
            assert!(s.nodes[&f.node].log.iter().any(|e| e.kind == LogKind::UserIn && e.text == "hello remote"));
        }
        let log = c.fetch_node_log(f.node, 0).unwrap();
        let entries = log["entries"].as_array().unwrap();
        assert!(entries.iter().any(|e| e["kind"] == "UserIn" && e["text"] == "hello remote"));
        let next = log["next_seq"].as_u64().unwrap();
        assert!(
            c.fetch_node_log(f.node, next).unwrap()["entries"]
                .as_array()
                .unwrap()
                .iter()
                .all(|e| e["seq"].as_u64().unwrap() >= next)
        );
        let state = c.fetch_state().unwrap();
        assert!(
            state["requests"]
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r["content"] == "hello remote" && r["from_name"] == "user")
        );

        assert!(c.send_message(f.node, "   ").is_err());
        assert!(c.send_message(9999, "x").is_err());

        c.stop_all().unwrap();
        assert!(
            f.rt.lock().nodes[&f.node].log.iter().any(|e| e.kind == LogKind::System && e.text.contains("전체 정지"))
        );
        assert!(wait_for(|| f.rt.lock().requests.values().all(|r| !r.open)));
    }

    /// Over HTTP, as the user and an editor of this or another PC see it: the switch goes on with
    /// a save, an agent's edit shows in `/mirror` and in a mirror, and the mirror's undo runs on
    /// the backend (docs/graph-edit-mcp-spec.md 6, 7).
    #[test]
    fn an_agents_graph_edit_reaches_editors_and_is_undone_through_the_backend() {
        let (f, others) = fixture_with_nodes(1);
        let gid = f.hub.active().unwrap().id.clone();
        let c = client(&f);
        // The switch, without the editor: the graph as /mirror gives it, sent back changed.
        let state = c.call("POST", &format!("/api/g/{gid}/mirror"), Some(&json!({}))).unwrap();
        let mut graph = state["graph"].clone();
        let boss = graph["nodes"].as_array_mut().unwrap().iter_mut().find(|n| n["id"] == f.node).unwrap();
        boss["allow_edit_graph"] = json!(true);
        let body = json!({ "graph": graph, "seen_rev": state["graph_rev"] });
        c.call("PUT", &format!("/api/g/{gid}/graph"), Some(&body)).unwrap();
        assert!(f.rt.tools_for(f.node).contains(&"edit_graph"));

        let rev = f.rt.tool_get_graph(f.node, &json!({})).unwrap()["rev"].as_u64().unwrap();
        let changes = json!([
            { "op": "add_agent", "name": "qa", "description": "checks the work" },
            { "op": "add_edge", "from": "agent-0", "to": "qa" }
        ]);
        let out = f.rt.tool_edit_graph(f.node, &json!({ "rev": rev, "changes": changes })).unwrap();
        let edit = out["rev"].as_u64().unwrap();
        let mirror_json = c.call("POST", &format!("/api/g/{gid}/mirror"), Some(&json!({}))).unwrap();
        let listed = &mirror_json["graph_edits"][0];
        assert_eq!((listed["id"].as_u64(), listed["by_name"].as_str()), (Some(edit), Some("boss")));
        assert_eq!(listed["summary"], json!(["qa 추가", "agent-0 → qa 연결"]));

        let mirror = AgentRuntime::attach(client(&f), &gid).unwrap();
        assert!(wait_for(|| mirror.lock().graph_edits().is_some_and(|e| e.len() == 1)));
        assert_eq!(mirror.undo_graph_edit(edit).unwrap(), "boss의 변경을 되돌렸어요");
        assert!(!f.rt.lock().graph.nodes.iter().any(|n| n.name == "qa"));
        assert!(wait_for(|| mirror.lock().graph_edits().is_some_and(|e| e[0].undone)));
        // The backend's refusal reaches the editor as it said it, with its status.
        let refused = mirror.undo_graph_edit(edit + 1000).unwrap_err();
        assert_eq!(
            refused,
            crate::runtime::UndoError::Refused {
                status: 409, message: "이 변경은 오래돼서 되돌릴 수 없어요".into()
            }
        );
        mirror.shutdown();
        let _ = others;
    }

    #[test]
    fn graph_edits_and_node_actions() {
        let f = fixture();
        let c = client(&f);
        let rev = f.rt.lock().graph_rev;
        let added = c.add_agent("codex", Some("helper"), Some("does math")).unwrap();
        let helper = added["id"].as_u64().unwrap();
        {
            let s = f.rt.lock();
            assert!(s.graph_rev > rev);
            assert!(s.nodes.contains_key(&helper), "runtime state created for the new agent");
            assert_eq!(s.graph.node(helper).unwrap().description, "does math");
        }
        assert!(c.add_agent("codex", Some("helper"), None).is_err(), "duplicate name");
        assert!(c.add_agent("nope", None, None).is_err());

        c.add_edge(f.node, helper).unwrap();
        assert!(f.rt.lock().graph.can_send(f.node, helper));
        assert!(c.add_edge(helper, f.node).is_err(), "cycle");
        c.remove_edge(f.node, helper).unwrap();
        assert!(c.remove_edge(f.node, helper).is_err());

        c.set_archived(helper, true).unwrap();
        assert!(f.rt.lock().graph.node(helper).unwrap().archived);
        c.set_archived(helper, false).unwrap();
        c.reset_node(f.node).unwrap();
        c.stop_node(f.node).unwrap();
        assert_eq!(c.fetch_state().unwrap()["nodes"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn terminal_endpoints() {
        let f = fixture();
        let c = client(&f);
        let t = c.fetch_terminal().unwrap();
        assert!(t["cwd"].is_string());
        assert_eq!(t["running"], false);
        assert!(c.run_terminal("").is_err());
        c.stop_terminal().unwrap();
    }

    #[test]
    fn serves_web_console_and_404s() {
        let f = fixture();
        let anon = test_client(f.server.port(), String::new());
        let (code, html) = anon.request_raw("GET", "/", None).unwrap();
        assert_eq!(code, 200);
        assert!(html.starts_with("<!doctype html>"));
        assert!(html.contains("Wovi") && html.contains("#d97757"));
        assert!(!html.contains(f.server.token()));
        assert_eq!(anon.request_raw("GET", "/nope", None).unwrap().0, 404);
        assert_eq!(client(&f).request_raw("GET", "/api/nope", None).unwrap().0, 404);
    }

    #[test]
    fn empty_store_has_no_graph_until_one_is_created() {
        let dir = std::env::temp_dir().join(format!("aig-empty-store-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        let hub = Hub::open(crate::store::Store::in_dir(dir.clone())).expect("hub");
        assert!(hub.index().graphs.is_empty(), "opening a store must not create an example graph");
        let server = RemoteServer::start("127.0.0.1:0", None, hub.clone()).expect("server");
        let c = test_client(server.port(), server.token().to_string());
        let (code, body) = c.request_raw("GET", "/api/state", None).unwrap();
        assert_eq!(code, 200);
        let state: Value = serde_json::from_str(&body).unwrap();
        assert!(state["graph"].is_null());
        assert_eq!(state["graphs"], json!([]));

        let ws = dir.join("work");
        std::fs::create_dir_all(&ws).unwrap();
        let (code, _) = c
            .request_raw("POST", "/api/store/open_workspace", Some(&json!({ "workspace": ws.display().to_string() })))
            .unwrap();
        assert_eq!(code, 200);
        let state = c.fetch_state().unwrap();
        assert!(state["nodes"].as_array().unwrap().is_empty(), "the created graph starts empty");
        server.stop();
        std::fs::remove_dir_all(&dir).ok();
    }

    /// `boss` handles a request of the user (`parent`) and asks the user question `q` about it:
    /// what `ask` leaves behind, made directly so no turn runs.
    fn boss_asks(f: &Fixture, parent: u64, q: u64, options: &[&str]) {
        use crate::runtime::{Ask, AskOption, Party, Request, RequestStatus};
        let mut s = f.rt.lock();
        let open = |id, from, to, pending, parent, ask| Request {
            id,
            from,
            to,
            pending,
            parent,
            open: true,
            status: RequestStatus::Open,
            content: format!("요청 {id}"),
            ask,
            ..Default::default()
        };
        s.requests.entry(parent).or_insert_with(|| open(parent, Party::User, f.node, 0, None, None));
        let ask = Ask {
            to_user: true,
            question: format!("질문 {q}?"),
            options: options.iter().map(|l| AskOption { label: l.to_string(), detail: String::new() }).collect(),
            ..Default::default()
        };
        s.requests.insert(q, open(q, Party::Node(f.node), 0, 0, Some(parent), Some(ask)));
        s.requests.get_mut(&parent).unwrap().pending += 1;
        s.nodes.get_mut(&f.node).unwrap().status = crate::runtime::Status::Waiting;
    }

    fn question(f: &Fixture, q: u64) -> crate::runtime::Request {
        f.rt.lock().requests[&q].clone()
    }

    #[test]
    fn the_user_answers_a_question_once_and_a_closed_one_says_why_and_how() {
        let f = fixture();
        let c = client(&f);
        let gid = f.hub.active().unwrap().id.clone();
        boss_asks(&f, 900, 901, &["장바구니", "최근 주문"]);
        let answer = |q: u64, body: Value| c.call("POST", &format!("/api/g/{gid}/question/{q}/answer"), Some(&body));
        // /api/graphs counts it and says who asks.
        let graphs = c.call("GET", "/api/graphs", None).unwrap();
        let status = &graphs["status"][&gid];
        assert_eq!(status["questions"], 1, "{graphs}");
        assert_eq!(status["question_nodes"], json!([{ "id": f.node, "name": "boss", "request": 901 }]));
        // An unknown choice, nothing at all, an unknown question.
        assert!(answer(901, json!({ "choice": "없는 것" })).unwrap_err().to_string().contains("400"));
        assert!(answer(901, json!({})).unwrap_err().to_string().contains("400"));
        assert!(answer(999, json!({ "text": "응" })).unwrap_err().to_string().contains("404"));
        // The answer closes it; the same answer again (a lost response) succeeds.
        let body = json!({ "choice": "장바구니", "text": "첫 줄에 오류를 두세요" });
        assert_eq!(answer(901, body.clone()).unwrap()["ok"], true);
        let q = question(&f, 901);
        assert!(!q.open);
        assert!(matches!(
            q.ask.unwrap().outcome,
            Some(crate::runtime::AskOutcome::Answered { choice: Some(ref c), .. }) if c == "장바구니"
        ));
        assert_eq!(answer(901, body).unwrap()["ok"], true);
        // Another answer is 409 with the one it got.
        let err = answer(901, json!({ "choice": "최근 주문" })).unwrap_err().to_string();
        assert!(err.contains("409") && err.contains("앞의 답: 장바구니 · 첫 줄에 오류를 두세요"), "{err}");
        assert_eq!(c.call("GET", "/api/graphs", None).unwrap()["status"][&gid]["questions"], 0);
        // "알아서 해 주세요".
        boss_asks(&f, 900, 902, &[]);
        assert_eq!(answer(902, json!({ "delegate": true })).unwrap()["ok"], true);
        assert_eq!(question(&f, 902).ask.unwrap().outcome, Some(crate::runtime::AskOutcome::Delegated));
    }

    /// `POST /api/node/{id}/steer` (steer spec 3): what it answers, and its refusals.
    #[test]
    fn the_steer_route_joins_queues_and_refuses_in_words() {
        use crate::runtime::{InboxItem, RequestStatus, Status};
        let f = fixture();
        let c = client(&f);
        let path = format!("/api/node/{}/steer", f.node);
        let steer = |body: Value| c.call("POST", &path, Some(&body));
        let refused = |body: Value| {
            let e = steer(body).unwrap_err().downcast::<RemoteApiError>().unwrap();
            (e.status, e.message)
        };
        let no = |status: u16, text: &str| (status, text.to_string());
        assert_eq!(refused(json!({ "text": "words" })), no(409, "지금 일하는 중이 아니에요"));
        assert_eq!(refused(json!({ "text": " " })), no(400, "메시지를 입력해 주세요"));
        assert_eq!(refused(json!({ "text": "words", "working_on": "x" })).0, 400);
        // A turn runs on `working`; `waiting` waits. No CLI is started.
        let (working, waiting) = {
            let mut s = f.rt.lock();
            s.nodes.get_mut(&f.node).unwrap().status = Status::Running;
            drop(s);
            let working = f.rt.user_message(f.node, "the task".into()).unwrap().request_id;
            let waiting = f.rt.user_message(f.node, "use tabs".into()).unwrap().request_id;
            let mut s = f.rt.lock();
            s.requests.get_mut(&working).unwrap().started_ms = Some(1);
            let n = s.nodes.get_mut(&f.node).unwrap();
            n.active = Some(working);
            n.inbox.retain(|item| *item != InboxItem::Request(working));
            (working, waiting)
        };
        assert_eq!(refused(json!({ "request": working })), no(409, "이미 시작한 요청이에요"));
        assert_eq!(refused(json!({ "request": 9999 })), no(409, "대기 중인 내 메시지만 전할 수 있어요"));
        // It saw another request: nothing is stopped, the words wait.
        let queued = steer(json!({ "text": "words", "working_on": 9999 })).unwrap();
        let new = queued["queued"].as_u64().unwrap();
        assert_eq!(queued, json!({ "queued": new }));
        assert_eq!(f.rt.lock().requests[&new].content, "words");
        let joined = steer(json!({ "request": waiting, "working_on": working })).unwrap();
        assert_eq!(joined, json!({ "joined": working }));
        let s = f.rt.lock();
        let m = &s.requests[&waiting];
        assert_eq!((m.status, m.joined_into), (RequestStatus::Cancelled, Some(working)));
        let line = s.nodes[&f.node].log.iter().find(|e| e.req_id == Some(waiting)).unwrap();
        assert!(line.joined && line.text == "use tabs");
    }

    #[test]
    fn a_chat_message_answers_the_open_questions_unless_it_says_it_is_a_new_request() {
        let f = fixture();
        let c = client(&f);
        let message = |body: Value| c.call("POST", &format!("/api/node/{}/message", f.node), Some(&body));
        // A new request, though a question is open: the question stays.
        boss_asks(&f, 900, 901, &[]);
        let fresh = message(json!({ "content": "다른 일", "new_request": true })).unwrap();
        assert!(fresh["answered"].as_array().unwrap().is_empty());
        assert!(question(&f, 901).open);
        let new_id = fresh["request_id"].as_u64().unwrap();
        assert!(!f.rt.lock().requests[&new_id].is_user_question());
        // Without either field (an older app, the web console), the chat answers it; the answer
        // reads as the receipt older apps know.
        let got = message(json!({ "content": "장바구니로 해" })).unwrap();
        assert_eq!(got["answered"], json!([901]));
        assert_eq!(got["request_id"], 901);
        let receipt: crate::runtime::MessageReceipt = serde_json::from_value(got).unwrap();
        assert_eq!(receipt.request_id, 901);
        assert!(!question(&f, 901).open);
        // `answer_to` a closed question is 409 and not sent; the same words again succeed.
        let again = message(json!({ "content": "장바구니로 해", "answer_to": [901] })).unwrap();
        assert_eq!(again["answered"], json!([901]));
        let err = message(json!({ "content": "아니 최근 주문", "answer_to": [901] })).unwrap_err().to_string();
        assert!(err.contains("409") && err.contains("앞의 답: 장바구니로 해"), "{err}");
        let requests = f.rt.lock().requests.len();
        assert!(message(json!({ "content": "x", "answer_to": ["a"] })).unwrap_err().to_string().contains("400"));
        assert_eq!(f.rt.lock().requests.len(), requests, "nothing was sent");
        // The app's way of sending a new request says so, and the mirror's chat box answers.
        boss_asks(&f, 900, 902, &[]);
        let mirror = AgentRuntime::attach(client(&f), &f.hub.active().unwrap().id).unwrap();
        let fresh = mirror.user_message(f.node, "또 다른 일".into()).unwrap();
        assert_ne!(fresh.request_id, 902);
        assert!(question(&f, 902).open, "a resend or a retry is never an answer");
        let chat = mirror.chat_message(f.node, "그대로 해".into(), crate::runtime::MessageIntent::Auto).unwrap();
        assert_eq!(chat.answered, vec![902]);
        let closed =
            mirror.chat_message(f.node, "바꿔".into(), crate::runtime::MessageIntent::AnswerTo(vec![902])).unwrap_err();
        assert!(closed.downcast_ref::<crate::runtime::QuestionClosed>().is_some(), "{closed:#}");
        mirror.shutdown();
    }

    #[test]
    fn the_timeline_state_names_the_user_not_agent_zero() {
        let f = fixture();
        boss_asks(&f, 900, 901, &[]);
        let state = client(&f).call("GET", "/api/state", None).unwrap();
        let q = state["requests"].as_array().unwrap().iter().find(|r| r["id"] == 901).unwrap().clone();
        assert_eq!(q["to_name"], "사용자");
        assert!(!state.to_string().contains("#0"), "{state}");
    }

    /// Steer spec 4: the web console shows a message that joined a request inside that request, as
    /// long as both are among the requests it gets.
    #[test]
    fn the_timeline_state_says_which_messages_show_inside_a_request() {
        use crate::runtime::{Request, RequestStatus};
        let f = fixture();
        let put = |r: Request| {
            f.rt.lock().requests.insert(r.id, r);
            f.rt.bump();
        };
        put(Request { id: 500, to: f.node, added: vec!["now".into(), "use tabs".into()], ..Default::default() });
        put(Request {
            id: 501,
            to: f.node,
            content: "use tabs".into(),
            status: RequestStatus::Cancelled,
            joined_into: Some(500),
            ..Default::default()
        });
        let c = client(&f);
        let sent = || c.call("GET", "/api/state", None).unwrap()["requests"].as_array().unwrap().clone();
        let of = |list: &[Value], id: u64| list.iter().find(|r| r["id"] == id).cloned();
        let list = sent();
        let (n, m) = (of(&list, 500).unwrap(), of(&list, 501).unwrap());
        assert_eq!((n["added_from"].clone(), n.get("shown_in")), (json!([null, 501]), None));
        assert_eq!((m["shown_in"].clone(), m.get("added_from")), (json!(500), None));
        // The app's mirror works it out by itself: nothing is added to the kept requests.
        assert!(!serde_json::to_string(&f.rt.lock().requests).unwrap().contains("shown_in"));

        // The request is just past what is sent: the message has nowhere to show but its card.
        for id in 502..500 + MAX_STATE_REQUESTS as u64 {
            put(Request { id, to: f.node, ..Default::default() });
        }
        assert_eq!(of(&sent(), 501).unwrap()["shown_in"], 500, "the last request that still fits");
        put(Request { id: 900, to: f.node, ..Default::default() });
        let list = sent();
        assert_eq!((list.len(), of(&list, 500)), (MAX_STATE_REQUESTS, None));
        assert!(of(&list, 501).unwrap().get("shown_in").is_none());
    }

    /// Ask-user stage 3 test 1, the backend's side: the web console's questions are `/api/inbox`'s,
    /// with every field its script reads; an agent's markup comes as text; the answer goes through
    /// the route the app uses and says whether the graph is paused.
    #[test]
    fn the_web_consoles_questions_are_the_inboxs_and_its_answer_is_the_apps() {
        let f = fixture();
        let c = client(&f);
        let gid = f.hub.active().unwrap().id.clone();
        boss_asks(&f, 900, 901, &["<b>장바구니</b>", "최근 주문"]);
        {
            let mut s = f.rt.lock();
            let ask = s.requests.get_mut(&901).unwrap().ask.as_mut().unwrap();
            ask.question = "<img src=x onerror=alert(1)> 무엇을?\u{202E}".into();
            ask.context = "**배경** https://example.com".into();
            ask.recommend = Some("<b>장바구니</b>".into());
        }
        f.rt.bump();
        // The agent shows as waiting for the user's answer; its question as waiting for it.
        let state = c.call("GET", &format!("/api/g/{gid}/state"), None).unwrap();
        assert_eq!(state["nodes"][0]["waiting_for_user"], true);
        let asked = state["requests"].as_array().unwrap().iter().find(|r| r["id"] == 901).unwrap();
        assert_eq!((asked["status"].as_str(), asked["ask"]["to_user"].as_bool()), (Some("Open"), Some(true)));
        let graphs = c.call("GET", "/api/graphs", None).unwrap();
        assert!(graphs["inbox_rev"].is_u64() && graphs["started_ms"].is_i64(), "{graphs}");
        let inbox = c.call("GET", "/api/inbox", None).unwrap();
        let q = inbox["questions"].as_array().unwrap().iter().find(|q| q["id"] == 901).unwrap().clone();
        for key in ["graph", "id", "name", "graph_name", "created_ms", "upstream_closed", "blocking", "path"] {
            assert!(!q[key].is_null(), "{key}: {q}");
        }
        assert_eq!(q["graph"], gid.as_str());
        assert_eq!(q["name"], "boss");
        assert!(q["path"]["agents"].is_array());
        assert_eq!(q["blocking"], true);
        assert_eq!(q["ask"]["question"], "<img src=x onerror=alert(1)> 무엇을?");
        assert_eq!(q["ask"]["context"], "**배경** https://example.com");
        assert_eq!(q["ask"]["options"][0]["label"], "<b>장바구니</b>");
        assert_eq!(q["ask"]["recommend"], "<b>장바구니</b>");
        // As the console sends it.
        let url = format!("/api/g/{}/question/{}/answer", gid, q["id"]);
        let out = c.call("POST", &url, Some(&json!({ "choice": "<b>장바구니</b>", "text": "첫 줄에" }))).unwrap();
        assert_eq!((out["ok"].clone(), out["paused"].clone()), (json!(true), json!(false)));
        assert!(!question(&f, 901).open);
        let state = c.call("GET", &format!("/api/g/{gid}/state"), None).unwrap();
        assert_eq!(state["nodes"][0]["waiting_for_user"], false);
        let after = c.call("GET", "/api/graphs", None).unwrap();
        assert_ne!(after["inbox_rev"], graphs["inbox_rev"]);
        let inbox = c.call("GET", "/api/inbox", None).unwrap();
        assert!(inbox["questions"].as_array().unwrap().iter().all(|q| q["id"] != 901));
        // A paused graph takes the answer and says so.
        boss_asks(&f, 900, 902, &[]);
        f.rt.lock().paused = true;
        let out = c.call("POST", &format!("/api/g/{gid}/question/902/answer"), Some(&json!({ "text": "네" }))).unwrap();
        assert_eq!(out["paused"], true);
        assert!(!question(&f, 902).open);
    }

    #[test]
    fn stop_releases_port_and_thread() {
        let f = fixture();
        let c = client(&f);
        c.fetch_state().unwrap();
        let start = Instant::now();
        f.server.stop();
        assert!(start.elapsed() < Duration::from_secs(3));
        assert!(!f.server.is_running());
        f.server.stop(); // idempotent
        let addr = SocketAddr::from(([127, 0, 0, 1], f.server.port()));
        // Free at once: a backend started again on it right away (a restart) gets it.
        std::net::TcpListener::bind(addr).expect("the port is free when stop returns");
        assert!(
            wait_for(|| TcpStream::connect_timeout(&addr, Duration::from_millis(300)).is_err()),
            "port should stop accepting connections"
        );
        assert!(c.fetch_state().is_err());
    }

    #[test]
    fn rejects_bad_body_and_large_body() {
        let f = fixture();
        let c = client(&f);
        let big = "x".repeat(MAX_BODY_BYTES as usize + 10);
        let r = c.request_raw("POST", &format!("/api/node/{}/message", f.node), Some(&json!({ "content": big })));
        // The server may close before reading everything; either a 413 or a broken connection is fine.
        if let Ok((code, _)) = r {
            assert_eq!(code, 413);
        }
        assert!(!f.rt.lock().requests.values().any(|r| r.content.len() > 1000));
    }

    #[test]
    fn helpers() {
        assert!(ct_eq(b"abc", b"abc"));
        assert!(!ct_eq(b"abc", b"abd"));
        assert!(!ct_eq(b"abc", b"abcd"));
        assert!(!ct_eq(b"", b"a"));
        assert_eq!(percent_decode("a%20b+c%2"), "a b c%2");
        assert_eq!(
            parse_query("since=5&token=ab%3D"),
            vec![("since".into(), "5".into()), ("token".into(), "ab=".into())]
        );
        assert_eq!(decode_chunked(b"3\r\nabc\r\n2;x\r\nde\r\n0\r\n\r\n").unwrap(), b"abcde");
        let (code, body) = parse_http_response(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}").unwrap();
        assert_eq!((code, body.as_str()), (200, "{}"));
    }

    #[test]
    fn ssh_tunnel_args_and_validation() {
        let args = ssh_args("me@box", 7878, 5000, Some(2222), Some("C:\\keys\\id"), Some("bastion"), true);
        let joined = args.join(" ");
        assert!(joined.starts_with("-N -T -C -o ExitOnForwardFailure=yes -o ServerAliveInterval=5 -o ServerAliveCountMax=3 -o TCPKeepAlive=yes -o ConnectTimeout=10 -o StrictHostKeyChecking=accept-new -o BatchMode=yes"));
        assert!(
            joined.contains("-J bastion")
                && joined.contains("-p 2222")
                && joined.contains("-o IdentitiesOnly=yes -i C:\\keys\\id")
        );
        assert!(joined.ends_with("-L 127.0.0.1:5000:127.0.0.1:7878 -- me@box"));
        let askpass_args = ssh_args("me@box", 7878, 5000, None, None, None, false);
        assert!(!askpass_args.iter().any(|a| a.contains("BatchMode")));
        assert!(validate_ssh_target("me@box").is_ok());
        assert!(SshTunnel::start("-oProxyCommand=calc", 7878, None, None, None).is_err());
        assert!(SshTunnel::start("me@box evil", 7878, None, None, None).is_err());
        assert!(SshTunnel::start("", 7878, None, None, None).is_err());
        assert!(free_local_port().unwrap() > 0);
        assert_eq!(decode_base64(&encode_base64(b"hello world")).unwrap(), b"hello world");
    }

    #[test]
    fn daemon_log_redacts_tokens_and_reads_tail() {
        let redacted =
            redact_log_secrets("url: http://127.0.0.1:7878/?token=abcdef0123456789&x=1\nAuth: Bearer secret123");
        assert!(!redacted.contains("abcdef0123456789"));
        assert!(!redacted.contains("secret123"));
        assert!(redacted.contains("token=***&x=1"));
        assert!(redacted.contains("Bearer ***"));

        let f = fixture();
        std::fs::write(crate::daemon_log::path(&f.dir), "first\nAuth: Bearer secret123\nlast\n").unwrap();
        let got = client(&f).call("GET", "/api/daemon/log?lines=2", None).unwrap();
        assert_eq!(got["lines"], "Auth: Bearer ***\nlast");
    }

    #[test]
    fn raw_attachment_endpoint_allows_uploaded_and_blocks_outside_paths() {
        let f = fixture();
        let backend = connect(&f, "att");
        let saved = backend.upload_attachment("png", b"\x89PNG\r\n\x1a\ntest").unwrap();
        let fetched = backend.fetch_file(&saved.to_string_lossy()).unwrap();
        assert_eq!(fetched, b"\x89PNG\r\n\x1a\ntest");
        let _ = std::fs::remove_file(&saved);

        // Outside file (in fixture dir, not a registered workspace or attachments_dir) is rejected with 403.
        let secret = f.dir.join("outside.txt");
        std::fs::write(&secret, b"nope").unwrap();
        assert!(backend.fetch_file(&secret.to_string_lossy()).is_err());
        let (code, _) = test_client(f.server.port(), "wrong-token".into())
            .request_raw("GET", "/api/attachments/raw?path=/etc/passwd", None)
            .unwrap();
        assert_eq!(code, 401);
    }

    /// F6 (attachments spec 4): any file up to 20 MB as it is, kept under the name rules; more is
    /// 413; `/api/ping` says the backend takes files.
    #[test]
    fn f6_files_are_uploaded_as_bytes_up_to_20_mb() {
        let f = fixture();
        let backend = connect(&f, "files");
        assert!(backend.can_attach_files());
        let ping = client(&f).call("GET", "/api/ping", None).unwrap();
        assert!(ping["features"].as_array().unwrap().iter().any(|v| v == "attach_files"), "{ping}");
        let saved = backend.upload_file("a/b.txt", b"hello").unwrap();
        let name = saved.file_name().unwrap().to_string_lossy().into_owned();
        assert!(name.ends_with("-a_b.txt"), "{name}");
        assert_eq!(std::fs::read(&saved).unwrap(), b"hello");
        assert!(saved.starts_with(crate::attachments::attachments_dir()), "{}", saved.display());
        let empty = backend.upload_file("", b"").unwrap();
        assert!(empty.file_name().unwrap().to_string_lossy().ends_with("-file"));
        let max = vec![7u8; crate::attachments::MAX_FILE_BYTES as usize];
        let big = backend.upload_file("보고서 (최종).pdf", &max).unwrap();
        assert_eq!(std::fs::metadata(&big).unwrap().len(), crate::attachments::MAX_FILE_BYTES);
        assert!(big.to_string_lossy().ends_with("-보고서 (최종).pdf"));
        // The raw route hands an uploaded file back.
        assert_eq!(backend.fetch_file(&saved.to_string_lossy()).unwrap(), b"hello");
        let over = vec![0u8; crate::attachments::MAX_FILE_BYTES as usize + 1];
        let (code, _) = client(&f)
            .request_bytes("POST", "/api/attachments/file?name=x.bin", "application/octet-stream", &over)
            .unwrap();
        assert_eq!(code, 413);
        assert!(backend.upload_file("x.bin", &over).is_err(), "the app refuses before sending too");
        let (code, _) = test_client(f.server.port(), "wrong".into())
            .request_bytes("POST", "/api/attachments/file?name=x", "application/octet-stream", b"x")
            .unwrap();
        assert_eq!(code, 401);
        // Review 460, 8: a cut upload (fewer bytes than its Content-Length) is not kept.
        let month = crate::attachments::month_dir().unwrap();
        let cut = || {
            std::fs::read_dir(&month)
                .unwrap()
                .flatten()
                .filter(|e| e.file_name().to_string_lossy().ends_with("-cut.bin"))
                .count()
        };
        let mut stream = std::net::TcpStream::connect(("127.0.0.1", f.server.port())).unwrap();
        stream.set_read_timeout(Some(TEST_TIMEOUT)).unwrap();
        let head = format!(
            "POST /api/attachments/file?name=cut.bin HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer {}\r\nContent-Length: 100\r\nConnection: close\r\n\r\n0123456789",
            f.server.token()
        );
        std::io::Write::write_all(&mut stream, head.as_bytes()).unwrap();
        stream.shutdown(std::net::Shutdown::Write).unwrap();
        let mut answer = String::new();
        std::io::Read::read_to_string(&mut stream, &mut answer).ok();
        // The connection ends when the backend is done with it; tiny_http may not answer a body
        // cut short, but if it does, it is a 400.
        assert!(answer.is_empty() || answer.starts_with("HTTP/1.1 400"), "{answer}");
        assert_eq!(cut(), 0);
        for p in [saved, empty, big] {
            std::fs::remove_file(p).ok();
        }
    }

    /// `docs/model-version-spec.md` V9: `/api/graphs` has the backend's table, empty at first, and
    /// a graph's turns note in it. V4: a restarted backend reads it again.
    #[test]
    fn v9_graphs_tell_what_each_claude_setting_ran_as() {
        let f = fixture();
        let told = || client(&f).call("GET", "/api/graphs", None).unwrap()["claude_models"].clone();
        assert_eq!(told(), json!([]), "an empty table, not a missing field");
        let models = f.rt.lock().models.clone();
        let now = chrono::Utc::now().timestamp_millis();
        models.note("opus", "claude-opus-5-6", now);
        assert_eq!(told(), json!([{ "asked": "opus", "id": "claude-opus-5-6", "ms": now }]));
        let again = Hub::open(crate::store::Store::in_dir(f.dir.clone())).unwrap();
        assert_eq!(serde_json::to_value(again.claude_models()).unwrap(), told());
        again.shutdown();
    }

    /// Claude's limits come with the polls of an app's window, which have the backend look them up
    /// without waiting for it. A status check or a backend swap asks for the same, but not for that.
    #[test]
    fn claudes_limits_are_looked_up_only_for_an_app_and_reach_every_place_that_shows_them() {
        let report = json!({"usage_report": {"rate_limits": {"limits": [
            {"kind": "session", "percent": 12, "resets_at": null}]}}});
        let cli = crate::runtime::cli_jobs::fake::usage_cli("2.1.355 (Claude Code)", &format!("{report}\n"));
        let sources = cli.sources("http://127.0.0.1:9/none".into());
        let f = fixture_opened(0, |store| Hub::open_with(store, sources).unwrap()).0;
        // The fake stands in for the other CLIs too.
        let asked = || {
            let calls = std::fs::read_to_string(cli.dir.join("calls")).unwrap_or_default();
            calls.lines().filter(|l| l.contains("-p /usage")).count()
        };
        let get = |path: &str| client(&f).call("GET", path, None).unwrap();
        let (log, turns) = {
            let s = f.rt.lock();
            (s.nodes[&f.node].log.len(), s.nodes[&f.node].turns)
        };
        for _ in 0..3 {
            assert_eq!(get("/api/graphs")["claude_quota"], Value::Null);
        }
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(asked(), 0, "no app looks");

        let app = crate::client::Backend {
            client: client(&f),
            remote_label: None,
            info: Default::default(),
            features: Default::default(),
        };
        let deadline = std::time::Instant::now() + TEST_TIMEOUT;
        let told = loop {
            let told = app.graphs_status().unwrap()["claude_quota"].clone();
            if !told.is_null() {
                break told;
            }
            assert!(std::time::Instant::now() < deadline, "the lookup never showed");
            std::thread::sleep(Duration::from_millis(20));
        };
        assert_eq!(
            (&told["windows"][0]["label"], &told["windows"][0]["used_percent"]),
            (&json!("5시간"), &json!(12.0))
        );
        // The same for the usage tab of this PC and of another one.
        assert_eq!(get("/api/quota/claude"), told);
        assert_eq!(get("/api/quota")["claude"]["Available"], told);
        assert_eq!(get("/api/graphs")["claude_quota"], told);
        assert_eq!(asked(), 1);
        // It is no agent's turn.
        let s = f.rt.lock();
        let node = &s.nodes[&f.node];
        assert_eq!((node.log.len(), node.turns, node.usage.has_usage, &node.session_id), (log, turns, false, &None));
    }

    /// `docs/runtime-defaults-spec.md` 6, items 6, 19, 24–27: `/api/health` reads the CLIs'
    /// defaults again first, per machine and per agent's folder, with nothing else from the files.
    #[test]
    fn health_reads_the_clis_defaults_again_and_nothing_else() {
        use crate::runtime::defaults::{Origin, Sources};
        use std::path::MAIN_SEPARATOR as SEP;
        let f = fixture();
        let home = f.dir.join("home");
        let work = f.dir.join("work");
        std::fs::create_dir_all(home.join(".claude")).unwrap();
        std::fs::create_dir_all(work.join(".claude")).unwrap();
        let settings = home.join(".claude").join("settings.json");
        let secret = "sk-test-SECRET";
        let write = |effort: &str| {
            let text = json!({"model": "opus", "effortLevel": effort, "env": {"ANTHROPIC_API_KEY": secret}});
            std::fs::write(&settings, text.to_string()).unwrap();
        };
        write("xhigh");
        std::fs::write(work.join(".claude").join("settings.json"), r#"{"model":"sonnet"}"#).unwrap();
        f.hub.defaults().set_sources(Sources { home: Some(home.clone()), ..Sources::default() });
        let mut g = f.rt.lock().graph.clone();
        g.node_mut(f.node).unwrap().workdir = work.display().to_string();
        f.rt.sync_graph(&g);
        let gid = f.hub.active().unwrap().id.clone();

        let health = || client(&f).call("GET", "/api/health", None).unwrap();
        let claude =
            |h: &Value| h["runtimes"].as_array().unwrap().iter().find(|r| r["runtime"] == "ClaudeCli").cloned();
        let h = health();
        let machine = claude(&h).expect("the Claude entry")["defaults"].clone();
        assert_eq!(machine["model"]["value"], "opus");
        assert_eq!(
            machine["model"]["from"],
            json!({"kind": "file", "path": format!("~{SEP}.claude{SEP}settings.json"), "key": "model"})
        );
        assert_eq!(machine["effort"]["value"], "xhigh");
        let node = h["workdirs"].as_array().unwrap().iter().find(|w| w["graph_id"] == gid.as_str()).unwrap().clone();
        assert_eq!(node["defaults"]["model"]["value"], "sonnet", "the folder's settings come first");
        let from: Origin = serde_json::from_value(node["defaults"]["model"]["from"].clone()).unwrap();
        assert!(matches!(&from, Origin::File { path, .. } if path.ends_with("settings.json") && path.contains("work")));
        assert!(!h.to_string().contains(secret));

        // The agent's tools see the same snapshot.
        let me = {
            let s = f.rt.lock();
            s.defaults.for_node(&s.graph, s.graph.node(f.node).unwrap())
        };
        assert_eq!(me.and_then(|d| d.model).map(|m| m.value).as_deref(), Some("sonnet"));

        // Changed on disk: the next answer has it.
        write("low");
        let later = std::time::SystemTime::now() + std::time::Duration::from_secs(5);
        std::fs::File::options().write(true).open(&settings).unwrap().set_modified(later).unwrap();
        assert_eq!(claude(&health()).unwrap()["defaults"]["effort"]["value"], "low");

        // Broken right beside the secret: only where, never what.
        std::fs::write(&settings, format!(r#"{{"env":{{"ANTHROPIC_API_KEY":"{secret}" x}}}}"#)).unwrap();
        let h = health();
        let machine = claude(&h).unwrap()["defaults"].clone();
        assert!(machine["model"].is_null() && machine["effort"].is_null(), "{machine}");
        let problem = machine["problems"][0].as_str().unwrap();
        assert!(problem.contains("형식이 잘못됐어요"), "{problem}");
        assert!(!h.to_string().contains(secret));
        let log = std::fs::read_to_string(crate::daemon_log::path(&f.dir)).unwrap_or_default();
        assert!(!log.contains(secret));
    }

    /// Reply-rules spec test 30: the log the web console gets says how each line folds, as
    /// `fold_marks` judges the node's whole log; not yet for the turn running now.
    #[test]
    fn node_log_says_how_lines_fold() {
        use crate::runtime::{LogEntry, ReqId, Status, fold_marks};
        use serde::Deserialize;
        let f = fixture();
        let c = client(&f);
        let line = |kind, text: &str, turn| LogEntry { kind, text: text.into(), turn_id: turn, ..Default::default() };
        let request = |req: ReqId, turn| LogEntry {
            req_id: Some(req),
            peer: Some("lead".into()),
            turn_req: Some(req),
            ..line(LogKind::RequestIn, &format!("← lead (req {req}): do it"), turn)
        };
        let answer = |req: ReqId, body: &str, turn| LogEntry {
            req_id: Some(req),
            peer: Some("lead".into()),
            ..line(LogKind::ReplyOut, &format!("→ lead (req {req}): {body}"), turn)
        };
        let text = |body: &str, turn| line(LogKind::Assistant, body, turn);
        let end = |turn| line(LogKind::System, "턴 종료 · 3s", turn);

        let (running, from) = {
            let mut s = f.rt.lock();
            let st = s.nodes.get_mut(&f.node).unwrap();
            st.status = Status::Running;
            let now = st.running_turn().unwrap();
            let done = |n: u64| Some(now + n);
            let lines = [
                // Answered with reply_message, then a closing text (tests 19, 20).
                request(5, done(1)),
                answer(5, "the result", done(1)),
                text("정리했어요", done(1)),
                end(done(1)),
                request(6, done(2)),
                answer(6, "same words", done(2)),
                text("  same words\n", done(2)),
                // The last text sent as the answer when the turn ended (test 21).
                request(7, done(3)),
                text("done", done(3)),
                end(done(3)),
                answer(7, "done", done(3)),
                // Another request answered only (test 22), and lines without turns (test 24).
                request(8, done(4)),
                answer(9, "for Q", done(4)),
                text("still on 8", done(4)),
                answer(10, "old", None),
                text("old text", None),
                // The turn running now.
                request(11, Some(now)),
                answer(11, "live", Some(now)),
                text("after the answer", Some(now)),
            ];
            let mut from = None;
            for (seq, mut e) in (st.log_next_seq()..).zip(lines) {
                e.seq = seq;
                if e.turn_id == Some(now) && from.is_none() {
                    from = Some(seq);
                }
                st.log.push(e);
            }
            (now, from.unwrap())
        };

        // (seq, folded_into, fold_kind) of every line the answer has.
        let shown = |since: u64| {
            let page = c.fetch_node_log(f.node, since).unwrap();
            let lines: Vec<(u64, Option<u64>, Option<String>)> = page["entries"]
                .as_array()
                .unwrap()
                .iter()
                .map(|e| {
                    let kind = e.get("fold_kind").map(|k| k.as_str().unwrap().to_string());
                    (e["seq"].as_u64().unwrap(), e.get("folded_into").map(|i| i.as_u64().unwrap()), kind)
                })
                .collect();
            (page, lines)
        };
        let judged = |running: Option<u64>| {
            let s = f.rt.lock();
            let log = &s.nodes[&f.node].log;
            let marks = fold_marks(log, running);
            log.iter()
                .map(|e| {
                    let m = marks.iter().find(|m| m.seq == e.seq);
                    let kind = m.map(|m| serde_json::to_value(m.kind).unwrap().as_str().unwrap().to_string());
                    (e.seq, m.map(|m| m.into), kind)
                })
                .collect::<Vec<_>>()
        };

        let (page, all) = shown(0);
        assert_eq!(all, judged(Some(running)));
        let kinds: Vec<&str> = all.iter().filter_map(|l| l.2.as_deref()).collect();
        assert_eq!(kinds, ["closing", "same", "delivered"], "{all:?}");
        assert!(all.iter().filter(|l| l.0 >= from).all(|l| l.1.is_none()), "the running turn isn't judged");
        assert_eq!(page["running_from"], from);

        // In two pieces: a line keeps its mark even when what it folds into came before.
        let mid = all[2].0;
        let (_, tail) = shown(mid);
        assert_eq!(tail, all[2..]);

        // Read the way clients read log lines, with the new fields and without (older backends).
        let entries = Vec::<LogEntry>::deserialize(&page["entries"]).unwrap();
        assert_eq!(entries.len(), all.len());
        let older = json!([{ "time": "t", "kind": "Assistant", "text": "x", "seq": 1 }]);
        assert_eq!(Vec::<LogEntry>::deserialize(&older).unwrap()[0].seq, 1);
        let kept = serde_json::to_string(&f.rt.lock().nodes[&f.node].log).unwrap();
        assert!(!kept.contains("folded_into") && !kept.contains("fold_kind"), "the kept log has no marks");

        // The turn is over: asked again from its first line, its lines are judged.
        f.rt.lock().nodes.get_mut(&f.node).unwrap().status = Status::Idle;
        let (page, after) = shown(from);
        let start = all.iter().position(|l| l.0 == from).unwrap();
        assert_eq!(after, judged(None)[start..]);
        assert!(after.iter().any(|l| l.2.as_deref() == Some("closing")), "{after:?}");
        assert!(page.get("running_from").is_none());
    }
}

#[cfg(test)]
mod backend_tests {
    use super::tests::{TEST_TIMEOUT, test_client};
    use super::*;
    use crate::model::Graph;
    use crate::runtime::LogKind;

    /// The desktop app's view of a backend: a mirror runtime plus store operations over HTTP.
    #[test]
    fn mirror_follows_backend_and_forwards_edits() {
        let dir = std::env::temp_dir().join(format!("aig-mirror-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        let store = crate::store::Store::in_dir(dir.clone());
        let mut index = crate::store::StoreIndex::default();
        let mut g = Graph::default();
        let node = g.add_agent(Runtime::ClaudeCli, 0.0, 0.0);
        g.node_mut(node).unwrap().max_turns = 0; // never launches a CLI
        let meta =
            store.create_graph(&mut index, "", "t", &crate::model::Project { graph: g, ..Default::default() }).unwrap();
        store.set_active(&mut index, Some(meta.id.clone())).unwrap();
        let hub = Hub::open(store).unwrap();
        let server = RemoteServer::start("127.0.0.1:0", None, hub.clone()).unwrap();
        let backend = crate::client::Backend {
            client: test_client(server.port(), server.token().to_string()),
            remote_label: None,
            info: Default::default(),
            features: Vec::new(),
        };
        let backend_rt = hub.graph(&meta.id).unwrap().rt.clone();

        let mirror = AgentRuntime::attach(backend.client.clone(), &meta.id).unwrap();
        assert_eq!(mirror.lock().graph.nodes.len(), 1);

        // A chat message goes to the backend and its log comes back through the long poll.
        mirror.user_message(node, "hi from the app".into()).unwrap();
        assert!(
            backend_rt.lock().nodes[&node].log.iter().any(|e| e.kind == LogKind::UserIn && e.text == "hi from the app")
        );
        let deadline = Instant::now() + TEST_TIMEOUT;
        while !mirror.lock().nodes.get(&node).is_some_and(|n| n.log.iter().any(|e| e.text == "hi from the app")) {
            assert!(Instant::now() < deadline, "mirror never saw the log entry");
            std::thread::sleep(Duration::from_millis(30));
        }
        assert!(mirror.lock().requests.values().any(|r| r.content == "hi from the app"));

        // Graph edits are applied by the backend and adopted by the mirror.
        let mut edited = mirror.lock().graph.clone();
        let mut rev = mirror.lock().graph_rev;
        let second = edited.add_agent(Runtime::CodexCli, 100.0, 0.0);
        edited.node_mut(second).unwrap().name = "helper".into();
        mirror.sync_editor(&mut edited, &mut rev);
        mirror.wait_sent();
        mirror.take_graph_update(&mut rev);
        assert!(backend_rt.lock().graph.node(second).is_some_and(|n| n.name == "helper"));
        assert_eq!(rev, backend_rt.lock().graph_rev);
        assert!(edited.node(second).is_some());

        // Store operations go through the backend too.
        let sc = backend.store();
        let mut idx = sc.load_index().unwrap();
        let created = sc.create_graph(&mut idx, "", "second", &crate::model::Project::default()).unwrap();
        assert!(idx.graph(&created.id).is_some());
        sc.rename_graph(&mut idx, &created.id, "renamed").unwrap();
        assert_eq!(hub.index().graph(&created.id).unwrap().name, "renamed");

        // A copy has the same agents and edges, but no session and no log.
        backend_rt.lock().graph.node_mut(node).unwrap().session_id = Some("original".into());
        let copy = sc.duplicate_graph(&mut idx, &meta.id).unwrap();
        assert_ne!(copy.id, meta.id);
        assert_ne!(copy.name, meta.name);
        let copied = hub.store.load_graph(&copy.id).unwrap();
        assert_eq!(copied.graph.nodes.len(), 2);
        assert!(copied.graph.nodes.iter().all(|n| n.session_id.is_none()));
        assert!(copied.logs.is_empty() && copied.requests.is_empty());
        assert_eq!(sc.duplicate_graph(&mut idx, &meta.id).unwrap().name, format!("{} 2", copy.name));

        sc.delete_graph(&mut idx, &created.id).unwrap();
        assert!(hub.index().graph(&created.id).is_none());

        // Closing the app's mirror leaves the backend's agents alone.
        mirror.shutdown();
        assert!(!backend_rt.is_shutdown());

        // Saving writes the graph file.
        hub.save_changed();
        let saved = hub.store.load_graph(&meta.id).unwrap();
        assert!(saved.graph.node(second).is_some());
        server.stop();
        hub.shutdown();
        std::fs::remove_dir_all(&dir).ok();
    }
}
