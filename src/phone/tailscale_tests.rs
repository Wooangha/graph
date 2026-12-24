use std::sync::{Arc, Mutex};

use serde_json::json;

use super::*;

const NAME: &str = "pc.tail1.ts.net";

fn ours() -> Ours {
    Ours { port: Some(7879), before: [Some(7000), Some(7879)], https_port: 443 }
}

fn status() -> Value {
    json!({ "BackendState": "Running", "Self": { "DNSName": "PC.tail1.ts.net." }, "CertDomains": [NAME] })
}

/// A Serve configuration: on each HTTPS port, paths and where they lead.
fn serve(ports: &[(u16, &[(&str, &str)])]) -> Value {
    let mut config = json!({ "TCP": {}, "Web": {} });
    for (port, paths) in ports {
        config["TCP"][port.to_string()] = json!({ "HTTPS": true });
        let handlers: serde_json::Map<_, _> =
            paths.iter().map(|(path, to)| (path.to_string(), json!({ "Proxy": to }))).collect();
        config["Web"][format!("{NAME}:{port}")] = json!({ "Handlers": handlers });
    }
    config
}

/// What two answers of `tailscale` mean.
fn judged(status: &str, serve: &str) -> Verdict {
    let (status, serve) = (status.to_string(), serve.to_string());
    let run: Run = Box::new(move |args: &[&str]| Ran::Done {
        out: if args[0] == "status" { status.clone() } else { serve.clone() }.into_bytes(),
        cli: Cli::Plain,
    });
    judge(&read(&run), &ours())
}

fn with_serve(serve: Value) -> Verdict {
    judged(&status().to_string(), &serve.to_string())
}

const MINE: &str = "http://127.0.0.1:7879";
const OLD: &str = "http://127.0.0.1:7000";
const OTHER: &str = "http://127.0.0.1:3000";

/// 2a.9: each state of the table in spec 5.2.
#[test]
fn each_state_is_told_from_the_two_answers() {
    for (state, link) in [
        ("Stopped", Link::Stopped),
        ("NeedsLogin", Link::LoggedOut),
        ("NoState", Link::LoggedOut),
        ("NeedsMachineAuth", Link::NeedsApproval),
        ("Starting", Link::Starting),
        ("InUseOtherUser", Link::Unknown),
        ("", Link::Unknown),
    ] {
        let v = judged(&json!({ "BackendState": state }).to_string(), "{}");
        assert_eq!((v.link, v.read, v.command), (link, false, None), "{state}");
        assert_eq!(v.reason.is_some(), link == Link::Unknown);
    }

    let ready = with_serve(serve(&[(443, &[("/", MINE)])]));
    assert_eq!(ready.link, Link::Ready);
    assert_eq!((ready.url.as_deref(), ready.name.as_deref()), (Some("https://pc.tail1.ts.net"), Some("pc")));
    assert_eq!(ready.command, None);
    assert_eq!(with_serve(serve(&[(8443, &[("/", MINE)])])).url.as_deref(), Some("https://pc.tail1.ts.net:8443"));

    let open = "tailscale serve --bg --https=443 http://127.0.0.1:7879";
    for none in ["{}", "null", r#"{"TCP":null,"Web":null}"#] {
        let v = judged(&status().to_string(), none);
        assert_eq!((v.link, v.command.as_deref()), (Link::NoRoute, Some(open)), "{none}");
    }
    for domains in [json!([]), Value::Null] {
        let mut off = status();
        off["CertDomains"] = domains;
        let v = judged(&off.to_string(), "{}");
        assert_eq!((v.link, v.command.as_deref()), (Link::HttpsOff, Some(open)));
        // Only a guess: a way that is there says more.
        let v = judged(&off.to_string(), &serve(&[(443, &[("/", MINE)])]).to_string());
        assert_eq!(v.link, Link::Ready);
    }

    let moved = with_serve(serve(&[(8443, &[("/", OLD)])]));
    assert_eq!(moved.link, Link::PortMoved);
    assert_eq!(moved.command.as_deref(), Some("tailscale serve --bg --https=8443 http://127.0.0.1:7879"));

    let full = serve(&[(443, &[("/", OTHER)]), (8443, &[("/foo", MINE)]), (10443, &[("/", OTHER)])]);
    let v = with_serve(full);
    assert_eq!((v.link, v.command), (Link::NoRoom, None));

    let mut public = serve(&[(443, &[("/", MINE)])]);
    public["AllowFunnel"] = json!({ format!("{NAME}:443"): true });
    let v = with_serve(public);
    assert_eq!((v.link, v.command.as_deref()), (Link::Public, Some(open)), "public goes before ready");
}

#[test]
fn other_peoples_ports_are_left_alone() {
    let command = |serve: Value| with_serve(serve).command.unwrap_or_default();
    let port = |command: &str| command.split("--https=").nth(1).unwrap().split(' ').next().unwrap().to_string();
    let first_free = |serve: Value| port(&command(serve));
    assert_eq!(first_free(serve(&[(443, &[("/", OTHER)])])), "8443");
    assert_eq!(first_free(serve(&[(443, &[("/foo", OTHER)])])), "8443");
    assert_eq!(first_free(serve(&[(443, &[("/", OTHER)]), (8443, &[("/x", OTHER)])])), "10443");
    assert_eq!(first_free(json!({ "TCP": { "443": { "TCPForward": "127.0.0.1:22" } } })), "8443");
    assert_eq!(first_free(json!({ "TCP": { "443": { "HTTP": true } } })), "8443");
    let inner = serve(&[(443, &[("/", OTHER)])]);
    assert_eq!(first_free(json!({ "Foreground": { "a": inner } })), "8443");
    // A service has an address of its own; a file is no way to a port.
    assert_eq!(first_free(json!({ "Services": { "svc:x": inner } })), "443");
    let file = json!({ "Web": { format!("{NAME}:443"): { "Handlers": { "/": { "Path": "/srv" } } } } });
    assert_eq!(first_free(file), "8443");
    // Under a name this PC had before, it is no way in, but still somebody's.
    let old_name = |to: &str| json!({ "Web": { "old.tail1.ts.net:443": { "Handlers": { "/": { "Proxy": to } } } } });
    assert_eq!(first_free(old_name(OTHER)), "8443");
    assert_eq!(first_free(old_name(MINE)), "443");
}

#[test]
fn only_a_lasting_way_straight_to_the_port_is_ready() {
    let to = |target: &str| with_serve(serve(&[(443, &[("/", target)])])).link;
    for target in [MINE, "http://127.0.0.1:7879/", "http://localhost:7879", "127.0.0.1:7879"] {
        assert_eq!(to(target), Link::Ready, "{target}");
    }
    for target in ["http://127.0.0.1:7879/x", "https://127.0.0.1:7879", "http://10.0.0.1:7879", "http://[::1]:7879", ""]
    {
        assert_eq!(to(target), Link::NoRoute, "{target}");
    }
    let inner = serve(&[(443, &[("/", MINE)])]);
    let v = with_serve(json!({ "Foreground": { "a": inner } }));
    assert_eq!((v.link, v.way), (Link::NoRoute, None), "gone when its terminal is closed");
    let mut http = inner.clone();
    http["TCP"]["443"] = json!({ "HTTP": true });
    assert_eq!(with_serve(http).way, None, "not behind HTTPS");
    let mut bare = inner;
    bare["TCP"] = Value::Null;
    assert_eq!(with_serve(bare).link, Link::Ready, "a missing part doesn't fail it");
}

#[test]
fn other_paths_on_our_port_are_shown() {
    let v = with_serve(serve(&[(443, &[("/", MINE), ("/b\u{202e}", OTHER), ("/a", OTHER)]), (8443, &[("/c", OTHER)])]));
    assert_eq!((v.link, v.other_paths), (Link::Ready, vec!["/a".to_string(), "/b".into()]));
}

#[test]
fn making_it_private_is_offered_only_where_our_command_does_it() {
    let funneled = |mut config: Value, ports: &[u16]| {
        config["AllowFunnel"] = ports.iter().map(|p| (format!("{NAME}:{p}"), json!(true))).collect();
        let v = with_serve(config);
        assert_eq!((v.link, v.public), (Link::Public, true));
        v.command
    };
    let mine = serve(&[(8443, &[("/", MINE), ("/x", OTHER)])]);
    assert_eq!(funneled(mine, &[8443]).as_deref(), Some("tailscale serve --bg --https=8443 http://127.0.0.1:7879"));
    let tcp = json!({ "TCP": { "443": { "TCPForward": "127.0.0.1:7879" } } });
    assert_eq!(funneled(tcp.clone(), &[443]), None);
    let mut both = serve(&[(8443, &[("/", MINE)])]);
    both["TCP"]["443"] = tcp["TCP"]["443"].clone();
    assert_eq!(funneled(both, &[443, 8443]), None);
    assert_eq!(funneled(json!({ "Foreground": { "a": serve(&[(443, &[("/", MINE)])]) } }), &[443]), None);
}

/// 2a.9: values nobody knows, parts that aren't there, and broken answers.
#[test]
fn odd_answers_are_unknown_and_never_a_crash() {
    for bad in ["", "{", "[]", "null", "\"Running\"", "\u{0}", r#"{"BackendState":5}"#, "{}"] {
        let v = judged(bad, "{}");
        assert_eq!((v.link, v.read), (Link::Unknown, false), "{bad:?}");
        assert!(v.reason.is_some_and(|r| !r.contains('\n')));
    }
    for name in
        [Value::Null, json!(""), json!("."), json!("a b.ts.net"), json!("x$(id).ts.net"), json!("a..b"), json!(1)]
    {
        let mut odd = status();
        odd["Self"]["DNSName"] = name;
        assert_eq!(judged(&odd.to_string(), "{}").link, Link::Unknown, "{odd}");
    }
    for part in ["Self", "BackendState"] {
        let mut odd = status();
        odd[part] = Value::Null;
        assert_eq!(judged(&odd.to_string(), "{}").link, Link::Unknown, "{part}");
    }
    let mut old = status();
    old.as_object_mut().unwrap().remove("CertDomains");
    assert_eq!(judged(&old.to_string(), "{}").link, Link::NoRoute, "what isn't there says nothing");

    let good = status().to_string();
    let deep = format!("{}{}", "[".repeat(5000), "]".repeat(5000));
    for bad in ["", "{", "[]", "5", r#"{"Web":5}"#, r#"{"AllowFunnel":[]}"#, deep.as_str()] {
        assert_eq!(judged(&good, bad).link, Link::Unknown, "{:?}", &bad[..bad.len().min(20)]);
    }
    for odd in [
        json!({ "Web": { "x": null, "y:443": 5, "": {} }, "TCP": { "443": null, "x": 1 }, "New": [1, null] }),
        json!({ "Web": { format!("{NAME}:443"): { "Handlers": null } }, "Foreground": { "a": null, "b": 5 } }),
    ] {
        assert_eq!(with_serve(odd.clone()).link, Link::NoRoute, "{odd}");
    }
    let odd = json!({ "Web": { format!("{NAME}:443"): { "Handlers": { "/": 5 } } } });
    assert!(with_serve(odd).command.unwrap().contains("--https=8443"), "somebody's, whatever it is");
}

#[test]
fn a_command_that_does_not_answer_is_told_by_how_it_ended() {
    let judged = |status: fn() -> Ran, serve: fn() -> Ran| {
        let run: Run = Box::new(move |args: &[&str]| if args[0] == "status" { status() } else { serve() });
        let v = judge(&read(&run), &ours());
        (v.link, v.reason)
    };
    let done = || Ran::Done { out: status().to_string().into_bytes(), cli: Cli::Plain };
    assert_eq!(judged(|| Ran::Missing, || panic!("not asked")), (Link::Missing, None));
    assert_eq!(judged(|| Ran::Failed(Default::default()), || panic!("not asked")), (Link::Stopped, None));
    assert_eq!(judged(|| Ran::Unusable("왜"), || panic!("not asked")), (Link::Unknown, Some("왜")));
    assert_eq!(judged(done, || Ran::Unusable("왜")), (Link::Unknown, Some("왜")));
    assert_eq!(judged(done, || Ran::Failed(Default::default())).0, Link::Unknown);
    assert_eq!(judged(done, || Ran::Missing).0, Link::Missing);
}

#[test]
fn tailscale_is_only_asked_never_told() {
    let asked = Arc::new(Mutex::new(Vec::new()));
    let seen = asked.clone();
    read(
        &(Box::new(move |args: &[&str]| {
            seen.lock().unwrap().push(args.join(" "));
            Ran::Done { out: status().to_string().into_bytes(), cli: Cli::Plain }
        }) as Run),
    );
    assert_eq!(*asked.lock().unwrap(), ["status --json --peers=false", "serve status --json"]);
}

/// What fits where the backend runs. On Linux only root may change anything, and all may look.
#[test]
fn the_commands_are_fixed_text_and_numbers_that_fit_the_system() {
    let app = "TAILSCALE_BE_CLI=1 /Applications/Tailscale.app/Contents/MacOS/Tailscale";
    let table = [
        ("Linux", Cli::on_path("linux", false), "sudo tailscale", "tailscale"),
        ("Linux, as root", Cli::on_path("linux", true), "tailscale", "tailscale"),
        ("macOS", Cli::on_path("macos", false), "tailscale", "tailscale"),
        ("macOS, in the app", Cli::MacApp, app, app),
        ("Windows", Cli::on_path("windows", false), "tailscale", "tailscale"),
    ];
    for (system, cli, changes, looks) in table {
        let way = Way { https_port: 443, to: 7879 };
        let open = format!("{changes} serve --bg --https=443 http://127.0.0.1:7879");
        assert_eq!(open_command(cli, way), open, "{system}");
        assert_eq!(close_command(cli, 8443), format!("{changes} serve --https=8443 --set-path=/ off"), "{system}");
        assert_eq!(look_command(cli), format!("{looks} serve status"), "{system}");

        // Only where there may be no app to do it in.
        let up = system.starts_with("Linux").then(|| format!("{changes} up"));
        for (state, link, command) in [
            ("Stopped", Link::Stopped, &up),
            ("NeedsLogin", Link::LoggedOut, &up),
            ("NeedsMachineAuth", Link::NeedsApproval, &None),
        ] {
            let run: Run = Box::new(move |_: &[&str]| Ran::Done {
                out: json!({ "BackendState": state }).to_string().into_bytes(),
                cli,
            });
            let v = judge(&read(&run), &ours());
            assert_eq!((v.link, &v.command), (link, command), "{system}");
        }
        let v = judge(&read(&(Box::new(move |_: &[&str]| Ran::Failed(cli)) as Run)), &ours());
        assert_eq!((v.link, v.command), (Link::Stopped, up), "{system}: its service doesn't run");

        // The one that opens the way is also the one that makes it private, all the way to the card.
        let says = |serve: Value| {
            let run: Run = Box::new(move |args: &[&str]| Ran::Done {
                out: if args[0] == "status" { status().to_string() } else { serve.to_string() }.into_bytes(),
                cli,
            });
            judge(&read(&run), &ours())
        };
        assert_eq!(says(json!({})).command.as_deref(), Some(&*open), "{system}");
        let mut funnel = serve(&[(443, &[("/", "http://127.0.0.1:7879")])]);
        funnel["AllowFunnel"] = json!({ format!("{NAME}:443"): true });
        let public = says(funnel);
        assert_eq!((public.link, public.command.as_deref(), public.cli), (Link::Public, Some(&*open), cli), "{system}");
    }
}

/// A folder of a test, gone when it ends.
struct Dir(PathBuf);

impl Dir {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("wovi-ts-{tag}-{}", super::super::new_token().unwrap()));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).ok();
    }
}

#[test]
fn it_is_looked_for_on_path_but_never_in_the_current_folder() {
    let dir = Dir::new("find");
    let exe = dir.0.join(if cfg!(windows) { "tailscale.exe" } else { "tailscale" });
    std::fs::write(&exe, b"").unwrap();
    let on = |dirs: &[&std::path::Path]| {
        let found = find(&std::env::join_paths(dirs).unwrap());
        // One that is installed where it isn't on PATH doesn't count here.
        found.map(|f| f.path).filter(|p| p.starts_with(std::env::temp_dir()) || !p.is_absolute())
    };
    assert_eq!(on(&[std::path::Path::new("/nowhere"), &dir.0]), Some(exe));
    // The way from here to that folder, which as an absolute one is found.
    let cwd = std::env::current_dir().unwrap();
    let up: PathBuf = cwd.components().skip(1).map(|_| "..").collect();
    let relative = up.join(dir.0.components().skip(1).collect::<PathBuf>());
    if cfg!(unix) {
        assert!(relative.join("tailscale").is_file(), "{relative:?}");
    }
    for path in [relative.as_path(), "".as_ref(), ".".as_ref()] {
        assert_eq!(on(&[path]), None, "{path:?}");
    }
}

#[test]
fn a_program_that_is_not_there_is_missing() {
    let gone = Found { path: std::env::temp_dir().join("wovi-no-such-tailscale"), cli: Cli::Plain };
    assert!(matches!(run_found(&gone, &["status"], TIMEOUT), Ran::Missing));
}

/// Real processes: a script stands in for `tailscale`.
#[cfg(unix)]
mod fake {
    use super::*;

    fn fake(dir: &Dir, script: &str) -> Found {
        let path = dir.0.join("tailscale");
        // Written by another process: a file this one has open for writing, or that a fork of
        // another test still has, can't be run.
        let write = r#"printf '#!/bin/sh\n%s\n' "$1" > "$2" && chmod 700 "$2""#;
        let done = Command::new("/bin/sh").args(["-c", write, "sh", script]).arg(&path).status().unwrap();
        assert!(done.success());
        Found { path, cli: Cli::Plain }
    }

    fn out(ran: Ran) -> String {
        match ran {
            Ran::Done { out, .. } => String::from_utf8(out).unwrap(),
            Ran::Missing => "missing".into(),
            Ran::Failed(_) => "failed".into(),
            Ran::Unusable(why) => why.into(),
        }
    }

    #[test]
    fn it_gets_the_arguments_as_they_are_and_no_input() {
        let dir = Dir::new("args");
        let found = fake(&dir, r#"for a in "$@"; do echo "[$a]"; done; cat; echo end"#);
        let ran = run_found(&found, &["serve", "a b", "$(id)", "--x=/"], TIMEOUT);
        assert_eq!(out(ran), "[serve]\n[a b]\n[$(id)]\n[--x=/]\nend\n");
        let found = fake(&dir, "echo '{}'; echo secret >&2; exit 1");
        assert_eq!(out(run_found(&found, &[], TIMEOUT)), "failed");
    }

    #[test]
    fn a_whole_reading_goes_through_the_program() {
        let dir = Dir::new("read");
        let script = format!(
            r#"case "$*" in "status --json --peers=false") echo '{}';; "serve status --json") echo '{}';; *) exit 1;; esac"#,
            status(),
            serve(&[(443, &[("/", MINE)])])
        );
        let found = fake(&dir, &script);
        let reading = read(&(Box::new(move |args: &[&str]| run_found(&found, args, TIMEOUT)) as Run));
        assert_eq!(judge(&reading, &ours()).link, Link::Ready);
    }

    /// 2a.9: too slow. Killed with everything it started, and not left as a zombie.
    #[test]
    fn one_that_hangs_is_ended_in_time() {
        let dir = Dir::new("hang");
        let pids = dir.0.join("pids");
        let limit = Duration::from_millis(1500);
        let hangs = [
            "sleep 60",                             // it doesn't end
            "sleep 60 & echo $! >> \"$P\"; echo x", // it does, but what it started holds the pipe
            "exec >&-; sleep 60",                   // it says all there is, and stays
        ];
        for hang in hangs {
            std::fs::write(&pids, "").unwrap();
            let script = format!("P='{}'\necho $$ >> \"$P\"\n{hang}", pids.display());
            let began = Instant::now();
            assert_eq!(out(run_found(&fake(&dir, &script), &[], limit)), TOO_SLOW, "{hang}");
            assert!(began.elapsed() < Duration::from_secs(20), "{hang}");
            let started = std::fs::read_to_string(&pids).unwrap();
            assert!(!started.is_empty());
            for pid in started.lines().map(|pid| pid.parse::<u32>().unwrap()) {
                let until = Instant::now() + Duration::from_secs(10);
                while crate::runtime::pid_alive(pid) {
                    assert!(Instant::now() < until, "{pid} is left of {hang}");
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
        }
    }

    #[test]
    fn an_endless_answer_is_cut_off() {
        let dir = Dir::new("long");
        let began = Instant::now();
        let ran = run_found(&fake(&dir, "exec cat /dev/zero"), &[], Duration::from_secs(60));
        assert_eq!(out(ran), "Tailscale의 답이 너무 길어요");
        assert!(began.elapsed() < Duration::from_secs(30));
    }
}
