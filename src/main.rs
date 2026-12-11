mod attachments;
mod capabilities;
mod editor;
mod mcp;
mod model;
mod quota;
mod remote;
mod runtime;
mod store;
mod terminal;
mod text_input;

use gpui::{App, Application, Bounds, Focusable, WindowBounds, WindowOptions, prelude::*, px, size};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("--filetest") {
        filetest(&args[1..]);
        return;
    }
    if args.first().map(String::as_str) == Some("--selftest") {
        selftest(&args[1..]);
        return;
    }
    if args.first().map(String::as_str) == Some("--serve") {
        serve(&args[1..]);
        return;
    }
    // `agy models` hits the network; warm the list up off the UI thread.
    std::thread::spawn(|| model::Runtime::Agy.model_options());
    let runtime = runtime::AgentRuntime::start().expect("failed to start the agent runtime");
    Application::new().run(move |cx: &mut App| {
        text_input::bind_keys(cx);
        editor::bind_keys(cx);
        let bounds = Bounds::centered(None, size(px(1600.), px(920.)), cx);
        let window = cx
            .open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    titlebar: Some(gpui::TitlebarOptions { title: Some("AI Graph".into()), ..Default::default() }),
                    ..Default::default()
                },
                |_, cx| cx.new(|cx| editor::GraphEditor::new(runtime, cx)),
            )
            .expect("failed to open window");
        let editor_entity = window
            .update(cx, |view, window, cx| {
                let entity = cx.entity();
                let close_entity = entity.clone();
                window.on_window_should_close(cx, move |_, cx| {
                    close_entity.update(cx, |e, _| e.save_and_stop_all());
                    true
                });
                window.focus(&view.focus_handle(cx));
                cx.activate(true);
                entity
            })
            .ok();
        cx.on_window_closed(move |cx| {
            if cx.windows().is_empty() {
                if let Some(editor) = &editor_entity {
                    editor.update(cx, |e, _| e.save_and_stop_all());
                }
                cx.quit();
            }
        })
        .detach();
    });
}

/// `ai-graph --selftest [reverse|agy|agy-boss|spawn|group]`: runs a small exchange headlessly and prints the logs.
/// Default: Claude boss → Codex helper. `reverse`: Codex → Claude. `agy`: Claude → Antigravity.
/// `agy-boss`: Antigravity → Claude. `spawn`: the boss creates its helper with spawn_node and archives it.
/// `group`: the boss asks an array group; its leader splits the work with post_group.
/// Verifies the CLIs, the MCP server, async replies and wake-up.
pub fn selftest(args: &[String]) {
    use model::{Graph, GroupKind, Runtime};
    use runtime::{LogKind, Status};
    let mode = args.first().map(String::as_str).unwrap_or("");
    let model_for = |r: Runtime| match r {
        Runtime::ClaudeCli => "haiku".to_string(),
        Runtime::CodexCli => "gpt-6.1-terra".to_string(),
        Runtime::Agy => "gemini-4-neon-low".to_string(),
    };
    let rt = runtime::AgentRuntime::start().expect("runtime");
    let mut g = Graph::default();
    let (boss, prompt, answer) = match mode {
        "spawn" => {
            let a = g.add_agent(Runtime::ClaudeCli, 0., 0.);
            let n = g.node_mut(a).unwrap();
            n.name = "boss".into();
            n.model = model_for(Runtime::ClaudeCli);
            n.allow_spawn = true;
            (
                a,
                "Use spawn_node to create an agent named `calc` (description: answers arithmetic). Then use send_message to ask calc what 17*23 is, and end your turn. When its reply arrives, archive calc with archive_node and answer me with just the number.",
                "391",
            )
        }
        "group" => {
            let a = g.add_agent(Runtime::ClaudeCli, 0., 0.);
            let gid = g.add_group(GroupKind::Array, 3, Runtime::ClaudeCli, 0., 0.);
            g.group_mut(gid).unwrap().name = "team".into();
            let members = g.group(gid).unwrap().members.clone();
            for (i, m) in members.iter().enumerate() {
                let n = g.node_mut(*m).unwrap();
                n.model = model_for(Runtime::ClaudeCli);
                n.name = ["lead", "m1", "m2"][i].into();
                if i == 0 {
                    n.system_prompt = "Never compute anything yourself: split each request into parts, give one part to each group mate with post_group (mentions), end your turn, and when all replies are in, combine them and reply.".into();
                } else {
                    n.description = "Computes the arithmetic it is given".into();
                }
            }
            let n = g.node_mut(a).unwrap();
            n.name = "boss".into();
            n.model = model_for(Runtime::ClaudeCli);
            g.add_edge(a, gid).unwrap();
            (
                a,
                "Use send_message to ask the group `team` for the value of 17*23 + 4*5 (ask them to have m1 compute 17*23 and m2 compute 4*5), then end your turn. When the reply arrives, answer me with just the number.",
                "411",
            )
        }
        _ => {
            let (ra, rb) = match mode {
                "reverse" => (Runtime::CodexCli, Runtime::ClaudeCli),
                "agy" => (Runtime::ClaudeCli, Runtime::Agy),
                "agy-boss" => (Runtime::Agy, Runtime::ClaudeCli),
                _ => (Runtime::ClaudeCli, Runtime::CodexCli),
            };
            let a = g.add_agent(ra, 0., 0.);
            let b = g.add_agent(rb, 0., 0.);
            let n = g.node_mut(a).unwrap();
            n.name = "boss".into();
            n.model = model_for(ra);
            let n = g.node_mut(b).unwrap();
            n.name = "helper".into();
            n.model = model_for(rb);
            n.description = "Answers arithmetic questions".into();
            g.add_edge(a, b).unwrap();
            (
                a,
                "Use send_message to ask the agent `helper` what 17*23 is, then end your turn. When its reply arrives, answer me with just the number.",
                "391",
            )
        }
    };
    rt.sync_graph(&g);
    rt.user_message(boss, prompt.into());
    let mut printed = std::collections::HashMap::<u64, usize>::new();
    let start = std::time::Instant::now();
    loop {
        std::thread::sleep(std::time::Duration::from_millis(500));
        let s = rt.lock();
        let mut ids: Vec<u64> = s.nodes.keys().copied().collect();
        ids.sort();
        for id in ids {
            let st = &s.nodes[&id];
            let from = *printed.get(&id).unwrap_or(&0);
            let name = s.graph.node(id).map(|n| n.name.clone()).unwrap_or_default();
            for e in st.log.iter().skip(from) {
                println!("[{name} {}] {:?}: {}", e.time, e.kind, e.text.replace('\n', " ⏎ "));
            }
            printed.insert(id, st.log.len());
        }
        let busy = s.nodes.values().any(|n| n.status == Status::Running || n.queued() > 0)
            || s.requests.values().any(|r| r.open);
        if !busy && start.elapsed().as_secs() > 2 {
            let answered = s.nodes[&boss].log.iter().any(|e| e.kind == LogKind::ReplyOut && e.text.contains(answer));
            let extra = match mode {
                "spawn" => s.graph.nodes.iter().any(|n| n.spawned_by == Some(boss) && n.archived),
                "group" => s
                    .graph
                    .nodes
                    .iter()
                    .filter(|n| n.group.is_some() && !s.graph.is_leader(n.id))
                    .all(|n| s.nodes[&n.id].log.iter().any(|e| e.kind == LogKind::RequestIn)),
                _ => true,
            };
            let ok = answered && extra;
            println!(
                "\nSELFTEST {} (answer {answer}: {answered}, {mode} check: {extra})",
                if ok { "PASSED" } else { "FAILED" }
            );
            std::process::exit(if ok { 0 } else { 1 });
        }
        if start.elapsed().as_secs() > 600 {
            println!("\nSELFTEST TIMED OUT");
            std::process::exit(2);
        }
    }
}

/// `ai-graph --serve [addr] [--token <tok>]`: headless remote-control server.
/// Loads the last active graph (or creates the example one), serves the API and web console,
/// and saves changes back to the store every few seconds.
pub fn serve(args: &[String]) {
    let mut addr = remote::DEFAULT_BIND.to_string();
    let mut token = None;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--token" => match it.next() {
                Some(t) => token = Some(t.clone()),
                None => {
                    eprintln!("--token needs a value");
                    std::process::exit(2);
                }
            },
            s if !s.starts_with("--") => addr = s.to_string(),
            other => {
                eprintln!("unknown option {other}");
                std::process::exit(2);
            }
        }
    }
    // A bare host gets the default port.
    if addr.parse::<std::net::SocketAddr>().is_err() && !addr.contains(':') {
        addr = format!("{addr}:7878");
    }

    let store = store::Store::open_default();
    let mut index = match store.load_index() {
        Ok(i) => Some(i),
        Err(e) => {
            eprintln!("경고: 저장소 색인을 읽지 못했어요 ({e:#}). 이번 실행은 저장하지 않아요.");
            None
        }
    };
    let mut graph_id = None;
    let mut project = model::Project { graph: model::Graph::example(), ..Default::default() };
    if let Some(idx) = index.as_mut() {
        match idx.active_graph.clone() {
            Some(id) => match store.load_graph(&id) {
                Ok(p) => {
                    project = p;
                    graph_id = Some(id);
                }
                Err(e) => eprintln!("경고: 그래프 {id} 를 읽지 못했어요 ({e:#}). 예제 그래프로 실행하고 저장하지 않아요."),
            },
            None => match store.create_graph(idx, "", "", &project) {
                Ok(meta) => {
                    store.set_active(idx, Some(meta.id.clone())).ok();
                    graph_id = Some(meta.id);
                }
                Err(e) => eprintln!("경고: 새 그래프를 저장하지 못했어요 ({e:#})."),
            },
        }
    }

    let rt = runtime::AgentRuntime::start().expect("failed to start the agent runtime");
    rt.load_project(&project);
    let cwd = {
        let s = rt.lock();
        let ws = s.graph.workspace.trim().to_string();
        if ws.is_empty() { std::env::current_dir().unwrap_or_default() } else { std::path::PathBuf::from(ws) }
    };
    let terminal = terminal::TerminalRunner::new(cwd);
    let server = match remote::RemoteServer::start(&addr, token, rt.clone(), terminal) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("원격 서버를 시작하지 못했어요: {e:#}");
            std::process::exit(1);
        }
    };
    let loopback = server.addr().starts_with("127.") || server.addr().starts_with("[::1]");
    println!("AI Graph 원격 서버 실행 중 — {}", server.addr());
    println!("  토큰       : {}", server.token());
    println!("  웹 콘솔    : {}", server.web_url());
    println!("  SSH 터널   : (조작할 PC에서) {}", server.ssh_command("<user>@<이 컴퓨터>"));
    println!("               그다음 위 웹 콘솔 주소를 브라우저로 여세요.");
    if !loopback {
        println!("  주의: 루프백이 아닌 주소에 바인딩했어요. 평문 HTTP라 SSH 터널 사용을 권장해요.");
    }
    match &graph_id {
        Some(id) => println!("  그래프     : {id} (변경 사항은 자동 저장돼요)"),
        None => println!("  그래프     : 저장하지 않음"),
    }
    println!("Ctrl+C 로 종료합니다.");

    let mut seen = rt.version();
    loop {
        std::thread::sleep(std::time::Duration::from_secs(2));
        let v = rt.version();
        if v == seen {
            continue;
        }
        seen = v;
        if let (Some(idx), Some(id)) = (index.as_mut(), graph_id.as_deref()) {
            let graph = rt.lock().graph.clone();
            let snapshot = rt.snapshot(&graph);
            if let Err(e) = store.save_graph(idx, id, &snapshot) {
                eprintln!("저장 실패: {e:#}");
            }
        }
    }
}

/// `ai-graph --filetest <folder>`: each runtime creates `<runtime>.txt` in the workspace folder.
pub fn filetest(args: &[String]) {
    use model::{Graph, Runtime};
    use runtime::Status;
    let dir = std::path::PathBuf::from(args.first().expect("folder"));
    std::fs::create_dir_all(&dir).unwrap();
    let rt = runtime::AgentRuntime::start().expect("runtime");
    let mut g = Graph { workspace: dir.display().to_string(), ..Default::default() };
    let ids: Vec<(u64, Runtime)> = Runtime::ALL
        .iter()
        .map(|&r| {
            let id = g.add_agent(r, 0., 0.);
            g.node_mut(id).unwrap().model = match r {
                Runtime::ClaudeCli => "haiku".into(),
                Runtime::CodexCli => "gpt-6.1-terra".into(),
                Runtime::Agy => "gemini-4-neon-low".into(),
            };
            (id, r)
        })
        .collect();
    rt.sync_graph(&g);
    for (id, r) in &ids {
        let file = format!("{}.txt", r.label().to_lowercase());
        rt.user_message(*id, format!("Create a file named {file} in the current workspace folder containing exactly the text: ok. Then reply done."));
    }
    let start = std::time::Instant::now();
    loop {
        std::thread::sleep(std::time::Duration::from_millis(500));
        let s = rt.lock();
        let busy = s.nodes.values().any(|n| n.status == Status::Running || n.queued() > 0);
        if (!busy && start.elapsed().as_secs() > 2) || start.elapsed().as_secs() > 400 {
            for (id, r) in &ids {
                let file = dir.join(format!("{}.txt", r.label().to_lowercase()));
                let content = std::fs::read_to_string(&file).unwrap_or_default();
                println!("{:<12} {}", r.label(), if content.trim() == "ok" { "PASS".to_string() } else { format!("FAIL ({:?})", content) });
                for e in s.nodes[id].log.iter().filter(|e| matches!(e.kind, runtime::LogKind::Error | runtime::LogKind::Tool | runtime::LogKind::System)) {
                    println!("    {:?}: {}", e.kind, e.text.chars().take(160).collect::<String>());
                }
            }
            return;
        }
    }
}
