mod attachments;
mod editor;
mod mcp;
mod model;
mod quota;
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
