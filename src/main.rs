// The screen (docs/app-update-spec.md 2, `editor::update_check`) uses most of it.
#[cfg_attr(not(feature = "gui"), allow(dead_code))]
mod app_update;
mod attachments;
mod backoff;
mod capabilities;
mod client;
mod daemon;
mod daemon_log;
mod drawing;
#[cfg(feature = "gui")]
mod editor;
mod graph_diff;
mod graph_logs;
mod inbox;
mod machines;
mod mcp;
mod model;
// Until `remote` and the daemon call it (docs/mobile-spec.md 2a, the HTTP side).
#[cfg_attr(not(test), allow(dead_code))]
mod phone;
#[cfg(feature = "gui")]
mod pty;
mod quota;
mod quota_ahead;
mod release;
mod remote;
mod runtime;
mod store;
// The daemon keeps TerminalRunner; desktop-only launch helpers share this module.
#[cfg_attr(not(feature = "gui"), allow(dead_code))]
mod terminal;
#[cfg(feature = "gui")]
mod text_input;

#[cfg(feature = "gui")]
use gpui::{App, Bounds, Focusable, WindowBounds, WindowOptions, prelude::*, px, size};

/// Forgets what `cargo run` set for this process. The backend, its agents and the terminal would pass
/// it on, and a `cargo build` there would rebuild `ring` and everything on top of it, gpui included
/// (its build script watches these variables), and so would the next build in a normal terminal.
fn drop_cargo_run_env() {
    for (name, _) in std::env::vars_os() {
        if name.to_str().is_some_and(set_by_cargo_run) {
            // SAFETY: called first in `main`, before any other thread exists.
            unsafe { std::env::remove_var(&name) };
        }
    }
}

/// An app opened from Finder gets a bare PATH, without Homebrew or npm folders. The CLIs, `ssh` and the
/// terminal are started from here too, not only from the backend, so take the login shell's.
#[cfg(all(feature = "gui", target_os = "macos"))]
fn take_login_path() {
    if std::env::var_os("TERM").is_some() {
        return; // started in a terminal, which has it
    }
    if let Some(path) = machines::login_path::login_path() {
        // SAFETY: `main` calls this before it starts any thread. The one reading the shell's output may
        // be left after a timeout, and it doesn't touch the environment.
        unsafe { std::env::set_var("PATH", path) };
    }
}

/// `ai-graph --version`, alone.
fn is_version_query(args: &[String]) -> bool {
    matches!(args, [only] if only == "--version")
}

/// Not the ones people set themselves, like `CARGO_HOME` or `CARGO_TARGET_DIR`.
fn set_by_cargo_run(name: &str) -> bool {
    const NAMES: [&str; 7] = [
        "CARGO",
        "CARGO_BIN_NAME",
        "CARGO_CRATE_NAME",
        "CARGO_MANIFEST_DIR",
        "CARGO_MANIFEST_LINKS",
        "CARGO_MANIFEST_PATH",
        "CARGO_PRIMARY_PACKAGE",
    ];
    NAMES.contains(&name) || name.starts_with("CARGO_PKG_")
}

fn main() {
    drop_cargo_run_env();
    let args: Vec<String> = std::env::args().skip(1).collect();
    // First of all: the update runs the new app with it to check it (docs/app-update-spec.md 4.5).
    // No store, no backend, no login shell.
    if is_version_query(&args) {
        println!("{}", release::APP_VERSION);
        return;
    }
    if let Some(code) = machines::run_askpass_if_invoked(&args) {
        std::process::exit(code);
    }
    if args.first().map(String::as_str) == Some("--filetest") {
        filetest(&args[1..]);
        return;
    }
    if args.first().map(String::as_str) == Some("--selftest") {
        selftest(&args[1..]);
        return;
    }
    if matches!(args.first().map(String::as_str), Some("daemon" | "--daemon" | "--serve")) {
        daemon::run(&args[1..]);
        return;
    }
    if matches!(args.first().map(String::as_str), Some("status" | "stop")) {
        backend_command(&args[0]);
        return;
    }
    if args.first().map(String::as_str) == Some("connect-info") {
        connect_info_command(&args[1..]);
        return;
    }
    if args.first().map(String::as_str) == Some("machine") {
        if let Err(error) = machine_command(&args[1..]) {
            eprintln!("{error:#}");
            std::process::exit(1);
        }
        return;
    }
    // A new app that started only after the old one rolled back runs from the `.bad-` name: it says
    // so and ends before touching anything (docs/app-update-spec.md 4.5).
    #[cfg(feature = "gui")]
    if app_update::started_after_roll_back() {
        ended_after_roll_back();
    }
    #[cfg(all(feature = "gui", target_os = "macos"))]
    take_login_path();
    #[cfg(feature = "gui")]
    run_desktop(&args);
    #[cfg(not(feature = "gui"))]
    {
        eprintln!(
            "이 바이너리는 서버용 헤드리스 빌드예요. daemon, connect-info, status, stop, machine 명령을 사용하세요. 데스크톱 창은 GUI 빌드에서 열 수 있어요."
        );
        std::process::exit(2);
    }
}

/// Says why the window can't open and ends. Finder shows no output, so macOS gets a dialog too.
#[cfg(feature = "gui")]
fn startup_failed(message: &str) -> ! {
    eprintln!("{message}");
    #[cfg(target_os = "macos")]
    mac_dialog(message, "stop").output().ok();
    std::process::exit(1);
}

/// `osascript` showing `message` in a dialog with `icon` (`stop`, `note`).
#[cfg(all(feature = "gui", target_os = "macos"))]
fn mac_dialog(message: &str, icon: &str) -> std::process::Command {
    let show = format!(
        "display dialog (item 1 of argv) with title \"Wovi\" buttons {{\"OK\"}} default button 1 \
         with icon {icon} giving up after 300"
    );
    // The message goes in as an argument, so nothing in it is read as a script.
    let mut cmd = std::process::Command::new("/usr/bin/osascript");
    cmd.args(["-e", "on run argv", "-e", &show, "-e", "end run"]).arg(message);
    cmd
}

/// A new app that started only after the old one rolled back (docs/app-update-spec.md 4.5): says
/// so and ends at once, before the store, the update's mark or the backend. macOS's dialog stays
/// after this ends; Windows' message box waits for its OK.
#[cfg(feature = "gui")]
fn ended_after_roll_back() -> ! {
    let message = app_update::LATE_AFTER_ROLL_BACK;
    eprintln!("{message}");
    #[cfg(target_os = "macos")]
    {
        use std::process::Stdio;
        mac_dialog(message, "note").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().ok();
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONINFORMATION, MB_OK, MessageBoxW};
        let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
        let (text, title) = (wide(message), wide("Wovi"));
        // SAFETY: both strings end with a NUL and outlive the call; no owner window.
        unsafe { MessageBoxW(std::ptr::null_mut(), text.as_ptr(), title.as_ptr(), MB_OK | MB_ICONINFORMATION) };
    }
    std::process::exit(0);
}

/// macOS keeps an app's Quit and Hide in the menu bar, and Cmd+Q or the Dock can quit without the
/// window being closed first.
#[cfg(all(feature = "gui", target_os = "macos"))]
fn mac_app_menu(editor: Option<gpui::Entity<editor::GraphEditor>>, cx: &mut App) {
    use gpui::{Menu, MenuItem};
    let quitting = editor.clone();
    cx.on_action(move |_: &editor::Quit, cx| {
        // Not while the app is being swapped (the update's roll back).
        if quitting.as_ref().is_none_or(|e| e.update(cx, |e, cx| e.may_close_now(cx))) {
            cx.quit();
        }
    });
    cx.on_action(|_: &editor::HideApp, cx| cx.hide());
    cx.set_menus(vec![Menu {
        name: "Wovi".into(),
        items: vec![
            MenuItem::action("Wovi 숨기기", editor::HideApp),
            MenuItem::separator(),
            MenuItem::action("Wovi 종료", editor::Quit),
        ],
        disabled: false,
    }]);
    cx.on_app_quit(move |cx| {
        if let Some(editor) = &editor {
            editor.update(cx, |e, _| e.save_and_stop_all());
        }
        async {}
    })
    .detach();
}

#[cfg(feature = "gui")]
fn run_desktop(args: &[String]) {
    let DesktopArgs { remote: remote_selector, workspace: workspace_args, after_update } = match desktop_args(args) {
        Ok(options) => options,
        Err(error) => {
            eprintln!("{error:#}");
            std::process::exit(2);
        }
    };
    // Started by an update: mark that it started, then let the old app end before this one talks
    // to the backend (docs/app-update-spec.md 4.5). The screen reads the pid back.
    if let Some(old_pid) = after_update {
        app_update::set_after_update_pid(old_pid);
        app_update::begin_after_update(store::Store::open_default().root(), old_pid);
    }
    let open_workspace = workspace_to_open(&workspace_args, remote_selector.is_some());
    // `agy models` hits the network; warm the list up off the UI thread.
    std::thread::spawn(|| model::Runtime::Agy.model_options());
    model::warm_codex_models();
    // This PC's backend is always there; `--remote` adds the machine to show first.
    let backend = match client::connect_local() {
        Ok(backend) => backend,
        Err(e) => {
            startup_failed(&format!("Wovi 백엔드를 시작하지 못했어요: {e:#}"));
        }
    };
    let remote = remote_selector.map(|selector| {
        let root = store::Store::open_default().root().to_path_buf();
        let saved = machines::load_machines(&root);
        let cfg = find_machine(&saved, &selector).cloned().unwrap_or_else(|| {
            let (target, ssh_port) = machines::parse_ssh_target(&selector);
            machines::MachineCfg { label: selector, target, ssh_port, ..Default::default() }
        });
        match machines::bootstrap(&cfg) {
            Ok((backend, tunnel, info)) => {
                warn_protocol_mismatch(&info);
                editor::RemoteStart { cfg, backend, tunnel, info }
            }
            Err(state) => {
                startup_failed(&format!("{}에 연결하지 못했어요: {}", cfg.label, connection_state_text(&state)));
            }
        }
    });
    // Without a display gpui 0.3 would run with no window at all; fail as before instead.
    #[cfg(target_os = "linux")]
    let app = gpui_platform::linux(gpui::WindowingModes::WAYLAND | gpui::WindowingModes::X11);
    #[cfg(not(target_os = "linux"))]
    let app = gpui_platform::application();
    app.run(move |cx: &mut App| {
        // gpui 0.3 hides the pointer while typing; it never did before.
        cx.set_cursor_hide_mode(gpui::CursorHideMode::Never);
        text_input::bind_keys(cx);
        editor::bind_keys(cx);
        let window_size = size(px(1600.), px(920.));
        // Wider than a MacBook Air's screen, where the title bar's buttons would be out of reach. The
        // height leaves room for the menu bar and the Dock.
        #[cfg(target_os = "macos")]
        let window_size = cx.primary_display().map_or(window_size, |d| {
            let screen = d.bounds().size;
            window_size.min(&size(screen.width, screen.height - px(100.)))
        });
        let bounds = Bounds::centered(None, window_size, cx);
        // gpui opens the window on the next turn of its event loop.
        let opening = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(editor::title_bar::options()),
                // gpui 0.3 draws fewer frames while the window is in the background or the system
                // saves power. Not before: a streaming terminal or log stays as smooth as ever.
                inactive_frame_interval: None,
                low_power_frame_interval: None,
                thermal_frame_interval: None,
                ..Default::default()
            },
            |_, cx| cx.new(|cx| editor::GraphEditor::new(backend, remote, open_workspace, cx)),
        );
        cx.spawn(async move |cx| {
            let window = opening.await.expect("failed to open window");
            cx.update(|cx| {
                let editor_entity = window
                    .update(cx, |view, window, cx| {
                        let entity = cx.entity();
                        let close_entity = entity.clone();
                        window.on_window_should_close(cx, move |_, cx| {
                            // Not while the app is being swapped (the update's roll back).
                            close_entity.update(cx, |e, cx| {
                                let close = e.may_close_now(cx);
                                if close {
                                    e.save_and_stop_all();
                                }
                                close
                            })
                        });
                        window.focus(&view.focus_handle(cx), cx);
                        cx.activate(true);
                        entity
                    })
                    .ok();
                #[cfg(target_os = "macos")]
                mac_app_menu(editor_entity.clone(), cx);
                cx.on_window_closed(move |cx, _| {
                    if cx.windows().is_empty() {
                        if let Some(editor) = &editor_entity {
                            editor.update(cx, |e, _| e.save_and_stop_all());
                        }
                        cx.quit();
                    }
                })
                .detach();
            })
        })
        .detach();
    });
}

/// The desktop app's arguments.
#[cfg(feature = "gui")]
#[derive(Debug, PartialEq, Eq)]
struct DesktopArgs {
    remote: Option<String>,
    workspace: Vec<String>,
    /// `--after-update <pid>`: the old app's pid when an update started this one.
    after_update: Option<u32>,
}

#[cfg(feature = "gui")]
fn desktop_args(args: &[String]) -> anyhow::Result<DesktopArgs> {
    let mut remote = None;
    let mut workspace = Vec::new();
    let mut after_update = None;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if arg == "--after-update" {
            // Taken with its value, or the pid would open as a folder. Not a number: ignored.
            after_update = args.next().and_then(|pid| pid.trim().parse::<u32>().ok()).filter(|pid| *pid > 0);
        } else if arg == "--remote" {
            anyhow::ensure!(remote.is_none(), "--remote may only be specified once");
            let value = args
                .next()
                .filter(|value| !value.starts_with('-'))
                .ok_or_else(|| anyhow::anyhow!("--remote requires a machine label or SSH target"))?;
            remote = Some(value.clone());
        } else {
            workspace.push(arg.clone());
        }
    }
    Ok(DesktopArgs { remote, workspace, after_update })
}

#[cfg(feature = "gui")]
fn workspace_to_open(args: &[String], remote: bool) -> Option<String> {
    let folder = args.iter().find(|arg| !arg.starts_with('-'));
    if remote {
        // Only the remote backend can resolve a remote workspace path.
        return folder.cloned();
    }
    // `ai-graph <folder>` (or starting inside `.ai-graph/`'s parent) opens that workspace.
    folder
        .map(std::path::PathBuf::from)
        .filter(|path| path.is_dir())
        .or_else(|| std::env::current_dir().ok().filter(|path| path.join(store::WORKSPACE_DIR).is_dir()))
        .map(|path| {
            std::fs::canonicalize(&path).unwrap_or(path).display().to_string().trim_start_matches(r"\\?\").to_string()
        })
}

fn connect_info_command(args: &[String]) {
    let result = (|| -> anyhow::Result<machines::ConnectInfo> {
        anyhow::ensure!(args.iter().all(|arg| arg == "--json"), "usage: ai-graph connect-info [--json]");
        let info = client::ensure_local_daemon()?;
        #[cfg(windows)]
        let home = std::env::var("USERPROFILE").or_else(|_| std::env::var("HOME")).unwrap_or_default();
        #[cfg(not(windows))]
        let home = std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE")).unwrap_or_default();
        Ok(machines::ConnectInfo {
            ok: true,
            port: info.port,
            token: info.token,
            pid: info.pid,
            build_id: info.version,
            app_version: env!("CARGO_PKG_VERSION").to_string(),
            proto: info.proto,
            os: std::env::consts::OS.to_string(),
            store_root: store::Store::open_default().root().display().to_string(),
            home,
            error: None,
        })
    })();
    match result {
        Ok(info) => println!(
            "{}{}",
            machines::CONNECT_INFO_PREFIX,
            serde_json::to_string(&info).expect("serializing connection info")
        ),
        Err(error) => {
            println!(
                "{}{}",
                machines::CONNECT_INFO_PREFIX,
                serde_json::json!({ "ok": false, "error": format!("{error:#}") })
            );
            std::process::exit(1);
        }
    }
}

fn find_machine<'a>(list: &'a [machines::MachineCfg], selector: &str) -> Option<&'a machines::MachineCfg> {
    // Stable ids take precedence when another machine happens to use that id as its label.
    list.iter()
        .find(|cfg| cfg.id == selector)
        .or_else(|| list.iter().find(|cfg| cfg.label == selector))
        .or_else(|| list.iter().find(|cfg| cfg.target == selector))
        .or_else(|| {
            // `machine add host:2222` stores its port separately; accept the original spelling.
            let (target, port) = machines::parse_ssh_target(selector);
            port.and_then(|port| {
                list.iter().find(|cfg| {
                    let (saved_target, saved_port) = machines::parse_ssh_target(&cfg.target);
                    saved_target == target && cfg.ssh_port.or(saved_port) == Some(port)
                })
            })
        })
}

fn parse_machine_add(args: &[String], existing: &[machines::MachineCfg]) -> anyhow::Result<machines::MachineCfg> {
    use anyhow::{anyhow, bail, ensure};
    let raw_target = args.first().filter(|target| !target.starts_with('-')).ok_or_else(|| {
        anyhow!(
            "usage: ai-graph machine add <target> [--label L] [--ssh-port P] [-i KEY] [--cmd PATH] [--port N --token T]"
        )
    })?;
    let (target, ssh_port) = machines::parse_ssh_target(raw_target);
    ensure!(!target.trim().is_empty(), "SSH target must not be empty");
    let mut cfg = machines::MachineCfg { target, ssh_port, label: raw_target.clone(), ..Default::default() };
    let mut manual_port = None;
    let mut manual_token = None;
    let mut options = args[1..].iter();
    while let Some(option) = options.next() {
        ensure!(
            matches!(option.as_str(), "--label" | "--ssh-port" | "-i" | "--cmd" | "--port" | "--token"),
            "unknown machine add option {option}"
        );
        let value = options.next().ok_or_else(|| anyhow!("{option} requires a value"))?;
        match option.as_str() {
            "--label" => cfg.label = value.trim().to_string(),
            "--ssh-port" => cfg.ssh_port = Some(nonzero_port(value)?),
            "-i" => cfg.identity_file = Some(value.clone()),
            "--cmd" => cfg.remote_cmd = Some(value.clone()),
            "--port" => manual_port = Some(nonzero_port(value)?),
            "--token" => manual_token = Some(value.clone()),
            _ => unreachable!(),
        }
    }
    ensure!(!cfg.label.is_empty(), "machine label must not be empty");
    match (manual_port, manual_token) {
        (Some(port), Some(token)) if !token.trim().is_empty() => {
            cfg.manual = Some(machines::ManualEndpoint { port, token })
        }
        (None, None) => {}
        _ => bail!("manual endpoints require both --port and a nonempty --token"),
    }
    cfg.id = machines::slug_for(&cfg.label, existing);
    Ok(cfg)
}

fn nonzero_port(value: &str) -> anyhow::Result<u16> {
    let port = value.parse::<u16>().map_err(|_| anyhow::anyhow!("invalid port {value:?}: expected 1–65535"))?;
    anyhow::ensure!(port > 0, "port must be between 1 and 65535");
    Ok(port)
}

fn parse_machine_install(args: &[String]) -> anyhow::Result<(&str, Option<&str>)> {
    match args {
        [selector] if !selector.starts_with('-') => Ok((selector, None)),
        [selector, option, source] if !selector.starts_with('-') && option == "--from" && !source.trim().is_empty() => {
            Ok((selector, Some(source)))
        }
        _ => anyhow::bail!("usage: ai-graph machine install <id-or-label> [--from <path-or-url>]"),
    }
}

fn machine_command(args: &[String]) -> anyhow::Result<()> {
    use anyhow::{anyhow, bail, ensure};
    let root = store::Store::open_default().root().to_path_buf();
    let mut list = machines::load_machines(&root);
    match args.first().map(String::as_str) {
        Some("add") => {
            let cfg = parse_machine_add(&args[1..], &list)?;
            list.push(cfg);
            machines::save_machines(&root, &list)?;
            let cfg = list.last().expect("just added a machine");
            println!("Added {} [{}] — {}", cfg.label, cfg.id, cfg.target);
        }
        Some("ls") => {
            ensure!(args[1..].iter().all(|arg| arg == "--check"), "usage: ai-graph machine ls [--check]");
            let check = args.iter().any(|arg| arg == "--check");
            for cfg in &list {
                println!("{}\t{}\t{}", cfg.id, cfg.label, cfg.target);
                if check {
                    match machines::bootstrap(cfg) {
                        Ok((_backend, _tunnel, info)) => print_machine_connection(&info),
                        Err(state) => println!("  {}", connection_state_text(&state)),
                    }
                }
            }
        }
        Some("install") => {
            let (selector, source) = parse_machine_install(&args[1..])?;
            let cfg = find_machine(&list, selector).ok_or_else(|| anyhow!("unknown machine {selector:?}"))?.clone();
            // Never put a newer remote back to this version (docs/app-update-spec.md 7). A file
            // given with `--from` is the user's choice.
            let installed = if source.is_none() { machines::installed_app_version(&cfg) } else { None };
            app_update::install_precheck(installed.as_deref(), release::APP_VERSION, source.is_some())
                .map_err(|refused| anyhow!(refused))?;
            println!("{}에 Wovi를 설치하는 중이에요…", cfg.label);
            let installed_path = machines::install_remote(&cfg, &root, source)?;
            let saved = list.iter_mut().find(|saved| saved.id == cfg.id).expect("selected a saved machine");
            saved.remote_cmd = Some(installed_path.clone());
            let cfg = saved.clone();
            machines::save_machines(&root, &list)?;
            println!("설치 완료: {installed_path}");
            match machines::bootstrap(&cfg) {
                Ok((_backend, _tunnel, info)) => print_machine_connection(&info),
                Err(state) => bail!("설치는 완료했지만 연결 테스트에 실패했어요: {}", connection_state_text(&state)),
            }
        }
        Some(command @ ("rm" | "test")) => {
            ensure!(args.len() == 2, "usage: ai-graph machine {command} <id-or-label>");
            let cfg = find_machine(&list, &args[1]).ok_or_else(|| anyhow!("unknown machine {:?}", args[1]))?;
            if command == "rm" {
                let id = cfg.id.clone();
                list.retain(|cfg| cfg.id != id);
                machines::save_machines(&root, &list)?;
                println!("Removed {id}");
            } else {
                println!("Connecting to {} ({})…", cfg.label, cfg.target);
                let (_backend, _tunnel, info) =
                    machines::bootstrap(cfg).map_err(|state| anyhow!("{}", connection_state_text(&state)))?;
                print_machine_connection(&info);
            }
        }
        _ => bail!("usage: ai-graph machine <add|ls|rm|test|install> …"),
    }
    Ok(())
}

fn connection_state_text(state: &machines::ConnState) -> String {
    use machines::ConnState;
    match state {
        ConnState::Off => "Disconnected".into(),
        ConnState::Connecting => "Connecting".into(),
        ConnState::Installing => "Installing".into(),
        ConnState::Connected { proto_mismatch, remote_os } => {
            format!("Connected ({remote_os}){}", if *proto_mismatch { " — protocol mismatch" } else { "" })
        }
        ConnState::AuthErr(error) => format!("SSH authentication failed: {error}"),
        ConnState::NotInstalled(error) => format!("Wovi is not installed: {error}"),
        ConnState::Error(error) => format!("Connection failed: {error}"),
    }
}

fn print_machine_connection(info: &machines::ConnectInfo) {
    println!(
        "  Connected: pid {}, port {}, OS {}, protocol {}, build {}",
        info.pid, info.port, info.os, info.proto, info.build_id
    );
    warn_protocol_mismatch(info);
}

fn warn_protocol_mismatch(info: &machines::ConnectInfo) {
    if info.proto_mismatch() {
        eprintln!("Warning: remote protocol {} differs from local protocol {}", info.proto, daemon::PROTOCOL_VERSION);
    }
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
    rt.load_project(&model::Project { graph: g, ..Default::default() });
    rt.user_message(boss, prompt.into()).expect("accept selftest message");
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
    rt.load_project(&model::Project { graph: g, ..Default::default() });
    for (id, r) in &ids {
        let file = format!("{}.txt", r.label().to_lowercase());
        rt.user_message(*id, format!("Create a file named {file} in the current workspace folder containing exactly the text: ok. Then reply done.")).expect("accept filetest message");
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
                println!(
                    "{:<12} {}",
                    r.label(),
                    if content.trim() == "ok" { "PASS".to_string() } else { format!("FAIL ({:?})", content) }
                );
                for e in s.nodes[id].log.iter().filter(|e| {
                    matches!(e.kind, runtime::LogKind::Error | runtime::LogKind::Tool | runtime::LogKind::System)
                }) {
                    println!("    {:?}: {}", e.kind, e.text.chars().take(160).collect::<String>());
                }
            }
            return;
        }
    }
}

/// `ai-graph status`: shows the backend and its graphs. `ai-graph stop`: saves and stops it
/// (unfinished work is kept; the next start offers to continue it).
fn backend_command(cmd: &str) {
    let root = store::Store::open_default().root().to_path_buf();
    let Some(info) = daemon::read_info(&root).filter(|i| client::ping(i).is_ok()) else {
        println!("Wovi 백엔드가 실행 중이 아니에요. (앱을 열면 자동으로 시작돼요.)");
        return;
    };
    let c = remote::RemoteClient::new(info.port, info.token.clone());
    if cmd == "stop" {
        match c.call("POST", "/api/shutdown", Some(&serde_json::json!({}))) {
            Ok(_) => println!("백엔드를 종료하는 중이에요 (pid {}). 진행 중이던 작업은 저장돼요.", info.pid),
            Err(e) => eprintln!("종료 요청 실패: {e:#}"),
        }
        return;
    }
    println!("Wovi 백엔드 — {} (pid {})", info.addr, info.pid);
    println!("  웹 콘솔 : http://127.0.0.1:{}/?token={}", info.port, info.token);
    match c.call("GET", "/api/graphs", None) {
        Ok(v) => {
            for g in v["index"]["graphs"].as_array().into_iter().flatten() {
                let id = g["id"].as_str().unwrap_or_default();
                let st = &v["status"][id];
                let state = if st.is_null() {
                    "대기 (불러오지 않음)".to_string()
                } else {
                    format!(
                        "실행 {} · 답장 대기 {} · 오류 {} · 열린 요청 {}{}",
                        st["running"],
                        st["waiting"],
                        st["errors"],
                        st["open_requests"],
                        if st["paused"].as_bool() == Some(true) { " · 멈춘 작업 있음" } else { "" }
                    )
                };
                println!(
                    "  - {} [{}] {}",
                    g["name"].as_str().unwrap_or(id),
                    g["workspace"].as_str().unwrap_or(""),
                    state
                );
            }
        }
        Err(e) => eprintln!("그래프 목록을 읽지 못했어요: {e:#}"),
    }
}

#[cfg(test)]
mod command_tests {
    use super::*;

    fn args(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_string()).collect()
    }

    #[cfg(feature = "gui")]
    #[test]
    fn desktop_remote_target_is_not_used_as_a_workspace() {
        let parsed = desktop_args(&args(&["--remote", "user@box:2222", "project"])).unwrap();
        assert_eq!(parsed.remote.as_deref(), Some("user@box:2222"));
        assert_eq!(parsed.workspace, args(&["project"]));
        assert_eq!(workspace_to_open(&args(&["/remote/project"]), true).as_deref(), Some("/remote/project"));
        assert!(workspace_to_open(&[], true).is_none());
        assert!(desktop_args(&args(&["--remote"])).is_err());
        assert!(desktop_args(&args(&["--remote", "--other"])).is_err());
        assert!(desktop_args(&args(&["--remote", "one", "--remote", "two"])).is_err());
    }

    /// 8.13: `--after-update` and its value are taken out before the folder argument.
    #[cfg(feature = "gui")]
    #[test]
    fn after_update_and_its_pid_are_not_a_workspace() {
        let parsed = desktop_args(&args(&["--after-update", "4242", "project"])).unwrap();
        assert_eq!(parsed.after_update, Some(4242));
        assert_eq!(parsed.workspace, args(&["project"]));
        let parsed = desktop_args(&args(&["project", "--after-update", "soon"])).unwrap();
        assert_eq!((parsed.after_update, parsed.workspace), (None, args(&["project"])), "not a number: ignored");
        let parsed = desktop_args(&args(&["--after-update"])).unwrap();
        assert_eq!((parsed.after_update, parsed.workspace.len()), (None, 0));
        assert_eq!(desktop_args(&args(&["9"])).unwrap().after_update, None);
    }

    #[test]
    fn only_a_lone_version_flag_prints_the_version() {
        assert!(is_version_query(&args(&["--version"])));
        for other in [&[][..], &["--version", "x"], &["version"], &["daemon", "--version"]] {
            assert!(!is_version_query(&args(other)), "{other:?}");
        }
    }

    #[test]
    fn machine_add_combines_target_and_explicit_options() {
        let cfg = parse_machine_add(
            &args(&[
                "user@box:2222",
                "--label",
                "Work Box",
                "--ssh-port",
                "2200",
                "-i",
                "C:\\keys\\work key",
                "--cmd",
                "/opt/ai-graph",
                "--port",
                "7878",
                "--token",
                "secret",
            ]),
            &[],
        )
        .unwrap();
        assert_eq!(cfg.target, "user@box");
        assert_eq!(cfg.ssh_port, Some(2200));
        assert_eq!(cfg.label, "Work Box");
        assert_eq!(cfg.identity_file.as_deref(), Some("C:\\keys\\work key"));
        assert_eq!(cfg.remote_cmd.as_deref(), Some("/opt/ai-graph"));
        assert_eq!(cfg.manual, Some(machines::ManualEndpoint { port: 7878, token: "secret".into() }));
        assert!(cfg.auto_connect);
        let second = parse_machine_add(&args(&["other", "--label", "Work Box"]), std::slice::from_ref(&cfg)).unwrap();
        assert_ne!(second.id, cfg.id);
    }

    #[test]
    fn machine_add_rejects_incomplete_manual_endpoints_and_bad_ports() {
        for options in [
            args(&[]),
            args(&["box", "--label"]),
            args(&["box", "--label", " "]),
            args(&["box", "--port", "7878"]),
            args(&["box", "--token", "secret"]),
            args(&["box", "--port", "7878", "--token", " "]),
            args(&["box", "--ssh-port", "0"]),
            args(&["box", "--ssh-port", "65536"]),
            args(&["box", "--unknown", "value"]),
        ] {
            assert!(parse_machine_add(&options, &[]).is_err(), "accepted {options:?}");
        }
    }

    #[test]
    fn only_what_cargo_run_sets_is_dropped() {
        for name in ["CARGO", "CARGO_MANIFEST_DIR", "CARGO_PKG_NAME", "CARGO_PKG_VERSION_PRE"] {
            assert!(set_by_cargo_run(name), "{name}");
        }
        for name in
            ["CARGO_HOME", "CARGO_TARGET_DIR", "CARGO_BUILD_JOBS", "CARGO_PROFILE_DEV_DEBUG", "RUSTFLAGS", "PATH"]
        {
            assert!(!set_by_cargo_run(name), "{name}");
        }
    }

    #[test]
    fn machine_selection_prefers_id_then_accepts_label_or_target() {
        let first = machines::MachineCfg {
            id: "work".into(),
            label: "Work PC".into(),
            target: "me@box".into(),
            ssh_port: Some(2222),
            ..Default::default()
        };
        let second = machines::MachineCfg {
            id: "other".into(),
            label: "work".into(),
            target: "me@other".into(),
            ..Default::default()
        };
        let list = vec![second, first];
        for selector in ["work", "Work PC", "me@box", "me@box:2222"] {
            assert_eq!(find_machine(&list, selector).unwrap().id, "work");
        }
        assert!(find_machine(&list, "missing").is_none());
        assert!(find_machine(&list, "me@box:2200").is_none());
    }

    #[test]
    fn machine_install_accepts_default_source_file_or_url_and_rejects_bad_options() {
        for (input, selector, source) in [
            (args(&["work"]), "work", None),
            (
                args(&["work", "--from", "C:\\remote bins\\ai-graph-linux-x86_64"]),
                "work",
                Some("C:\\remote bins\\ai-graph-linux-x86_64"),
            ),
            (
                args(&["work", "--from", "https://example.com/ai-graph-linux-x86_64"]),
                "work",
                Some("https://example.com/ai-graph-linux-x86_64"),
            ),
        ] {
            assert_eq!(parse_machine_install(&input).unwrap(), (selector, source));
        }
        for input in [
            args(&[]),
            args(&["--from"]),
            args(&["work", "--from"]),
            args(&["work", "--from", " "]),
            args(&["work", "--other", "file"]),
            args(&["work", "extra"]),
        ] {
            assert!(parse_machine_install(&input).is_err(), "accepted {input:?}");
        }
    }
}
