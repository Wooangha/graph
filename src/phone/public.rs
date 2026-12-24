//! Whether the phone port can be reached from the internet (docs/mobile-spec.md 5.5), and the stop
//! while it can.

use std::net::IpAddr;

use serde_json::Value;

use super::tailscale::host_port;

/// The port on this computer a target leads to, however it is written: `http://127.0.0.1:7879`,
/// `localhost:7879/x`, `[::1]:7879`, `7879`.
fn local_port(target: &str) -> Option<u16> {
    let rest = target.split_once("://").map_or(target, |(_, rest)| rest);
    let authority = rest.split(['/', '?', '#']).next()?.rsplit('@').next()?;
    let (host, port) = authority.rsplit_once(':').unwrap_or(("", authority));
    let port = port.trim().parse().ok()?;
    let host = host.trim().trim_start_matches('[').trim_end_matches(']').trim_end_matches('.').to_ascii_lowercase();
    let local = match host.parse::<IpAddr>().map(|ip| ip.to_canonical()) {
        Ok(ip) => ip.is_loopback() || ip.is_unspecified(),
        // `127.1` and `2130706433` are addresses too, for some.
        Err(_) => {
            host == "localhost" || host.ends_with(".localhost") || host.bytes().all(|b| b.is_ascii_digit() || b == b'.')
        }
    };
    local.then_some(port)
}

/// Whether anything in `v` leads to one of `ports`: whatever the kind of handler is called.
fn leads_to(v: &Value, ports: &[u16]) -> bool {
    match v {
        Value::String(s) => local_port(s).is_some_and(|port| ports.contains(&port)),
        Value::Array(all) => all.iter().any(|v| leads_to(v, ports)),
        Value::Object(map) => map.values().any(|v| leads_to(v, ports)),
        _ => false,
    }
}

/// What a Serve configuration listens on, everywhere in it: foreground sessions and services have
/// configurations of their own inside.
#[derive(Default)]
struct Found<'a> {
    /// Without a host for TCP, which has none. `None` as the port: not to be made out.
    entries: Vec<(Option<String>, Option<u16>, &'a Value)>,
    funnels: Vec<(String, Option<u16>)>,
}

impl<'a> Found<'a> {
    /// `false` if a part isn't built as it should be: then what is public can't be told.
    fn collect(&mut self, config: &'a Value) -> bool {
        let map = match config {
            Value::Object(map) => map,
            Value::Array(all) => return all.iter().all(|v| self.collect(v)),
            _ => return true,
        };
        map.iter().all(|(key, part)| match (key.as_str(), part) {
            ("Web" | "TCP" | "AllowFunnel", Value::Null) => true,
            ("Web", Value::Object(web)) => {
                self.entries.extend(web.iter().map(|(at, entry)| {
                    let (host, port) = split(at);
                    (Some(host), port, entry)
                }));
                true
            }
            ("TCP", Value::Object(tcp)) => {
                self.entries.extend(tcp.iter().map(|(port, entry)| (None, port.parse().ok(), entry)));
                true
            }
            ("AllowFunnel", Value::Object(allowed)) => {
                let on = allowed.iter().filter(|(_, on)| !matches!(on, Value::Null | Value::Bool(false)));
                self.funnels.extend(on.map(|(at, _)| split(at)));
                true
            }
            ("Web" | "TCP" | "AllowFunnel", _) => false,
            _ => self.collect(part),
        })
    }
}

fn split(at: &str) -> (String, Option<u16>) {
    host_port(at).map_or_else(|| (at.to_ascii_lowercase(), None), |(host, port)| (host, Some(port)))
}

/// Whether [`exposed`] can tell.
pub(super) fn readable(serve: &Value) -> bool {
    (serve.is_object() || serve.is_null()) && Found::default().collect(serve)
}

/// The HTTPS and TCP ports open to the internet that lead to one of `ports` here. 0 stands for one
/// that can't be made out.
pub(super) fn exposed(serve: &Value, ports: &[u16]) -> Vec<u16> {
    let mut found = Found::default();
    found.collect(serve);
    let public = |host: &Option<String>, port: &Option<u16>| {
        found.funnels.iter().any(|(open_host, open_port)| {
            let same_port = port.is_none() || open_port.is_none() || port == open_port;
            same_port && host.as_ref().is_none_or(|host| host == open_host)
        })
    };
    let ours = found.entries.iter().filter(|(host, port, entry)| leads_to(entry, ports) && public(host, port));
    ours.map(|(_, port, _)| port.unwrap_or(0)).collect()
}

/// What a reading of Tailscale says about the phone port.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Seen {
    Public,
    Private,
    /// It couldn't be told: not a "no".
    Unread,
}

/// Why requests wait although nothing public was seen.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Hold {
    #[default]
    None,
    /// The backend just started: until the first reading ends, however it ends. The way can have
    /// been made public meanwhile.
    FirstReading,
    /// The user just turned the phone link on: until a reading says it is private. It can have been
    /// off because it was public.
    Verdict,
}

/// When a stop ends. The stop itself is `public_stop` in the file.
#[derive(Default)]
pub(super) struct Stop {
    hold: Hold,
    /// Readings in a row that said "private".
    private: u32,
    /// A reading has ended since the hold began, however it ended.
    looked: bool,
}

impl Stop {
    pub(super) fn starting() -> Self {
        Self { hold: Hold::FirstReading, ..Self::default() }
    }

    /// One "private" is enough now: turning it off and on is the user's way out of a stop.
    pub(super) fn turned_on() -> Self {
        Self { hold: Hold::Verdict, ..Self::default() }
    }

    pub(super) fn holds(&self) -> bool {
        self.hold != Hold::None
    }

    /// Still held only because the first reading takes a moment: it's soon over, one way or another.
    pub(super) fn first_look(&self) -> bool {
        self.holds() && !self.looked
    }

    pub(super) fn awaits_verdict(&self) -> bool {
        self.hold == Hold::Verdict
    }

    /// Whether requests are to be refused from here on, given that they were (`stopped`).
    pub(super) fn after(&mut self, stopped: bool, seen: Seen) -> bool {
        self.looked = true;
        match seen {
            Seen::Public => {
                *self = Self::default();
                true
            }
            Seen::Unread => {
                self.private = 0;
                if self.hold == Hold::FirstReading {
                    self.hold = Hold::None;
                }
                stopped
            }
            Seen::Private => {
                self.private = self.private.saturating_add(1);
                let enough = self.hold == Hold::Verdict || self.private >= 2;
                self.hold = Hold::None;
                stopped && !enough
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_target_on_this_computer_is_known_however_it_is_written() {
        for target in [
            "http://127.0.0.1:7879",
            "http://127.0.0.1:7879/a/b?c#d",
            "https+insecure://localhost:7879",
            "HTTP://LocalHost.:7879/",
            "http://me:pw@127.0.0.1:7879",
            "http://[::1]:7879",
            "[::ffff:127.0.0.1]:7879",
            "tls-terminated-tcp://localhost:7879",
            "127.0.0.1:7879",
            "127.0.0.53:7879",
            "127.1:7879",
            "0.0.0.0:7879",
            "[::]:7879",
            "app.localhost:7879",
            ":7879",
            "7879",
        ] {
            assert_eq!(local_port(target), Some(7879), "{target}");
        }
        for target in ["", "http://127.0.0.1", "http://192.168.0.2:7879", "nas:7879", "/srv/7879x", "[fd7a::1]:7879"] {
            assert_eq!(local_port(target), None, "{target}");
        }
    }

    fn exposes(serve: Value) -> bool {
        assert!(readable(&serve), "{serve}");
        !exposed(&serve, &[7879]).is_empty()
    }

    /// 2a.12: every place in the configuration, not only 443.
    #[test]
    fn a_public_way_to_our_port_is_found_everywhere() {
        let web = |at: &str, path: &str, to: &str| json!({ at: { "Handlers": { path: { "Proxy": to } } } });
        let ours = "http://127.0.0.1:7879";
        for port in [443, 8443, 10443, 5000] {
            let at = format!("pc.tail1.ts.net:{port}");
            let way = web(&at, "/", ours);
            assert!(exposes(json!({ "Web": way, "AllowFunnel": { &at: true } })), "{port}");
            assert!(!exposes(json!({ "Web": way, "AllowFunnel": { &at: false } })), "{port}");
            assert!(!exposes(json!({ "Web": way, "AllowFunnel": null })), "{port}");
            assert!(!exposes(json!({ "Web": way })), "{port}");
            // A foreground session has a configuration of its own, and so may what comes later.
            let inner = json!({ "Web": way, "AllowFunnel": { &at: true } });
            assert!(exposes(json!({ "Foreground": { "a1": inner } })), "{port}");
            assert!(exposes(json!({ "New": [{ "deeper": { "x": inner } }] })), "{port}");
            assert!(
                exposes(json!({ "Services": { "svc:x": { "Web": way } }, "AllowFunnel": { &at: true } })),
                "{port}"
            );
            assert!(exposes(json!({ "Foreground": { "a1": { "Web": way } }, "AllowFunnel": { &at: true } })), "{port}");
        }
        let at = "pc.tail1.ts.net:443";
        let open = json!({ at: true });
        assert!(exposes(json!({ "Web": web(at, "/deep/path", "localhost:7879"), "AllowFunnel": open })));
        assert!(exposes(json!({ "Web": web("PC.tail1.ts.net.:443", "/", ours), "AllowFunnel": open })));
        assert!(!exposes(json!({ "Web": web(at, "/", "http://127.0.0.1:3000"), "AllowFunnel": open })), "not ours");
        let other = web("pc.tail1.ts.net:8443", "/", ours);
        assert!(!exposes(json!({ "Web": other, "AllowFunnel": open })), "443 is another's");

        let tcp = |port: &str| json!({ port: { "TCPForward": "127.0.0.1:7879", "TerminateTLS": "pc.tail1.ts.net" } });
        assert!(exposes(json!({ "TCP": tcp("443"), "AllowFunnel": open })));
        assert!(exposes(json!({ "Services": { "svc:x": { "TCP": tcp("443") } }, "AllowFunnel": open })));
        assert!(!exposes(json!({ "TCP": tcp("10000"), "AllowFunnel": open })));
        assert!(exposes(json!({ "TCP": tcp("10000"), "AllowFunnel": { "pc.tail1.ts.net:10000": true } })));
        // What can't be made out is taken for the worse.
        assert!(exposes(json!({ "TCP": tcp("443"), "AllowFunnel": { "odd": true } })));
        assert!(exposes(json!({ "TCP": tcp("443"), "AllowFunnel": { at: "yes" } })));
        assert!(exposes(json!({ "TCP": { "443": { "NewForward": ["localhost:7879"] } }, "AllowFunnel": open })));
    }

    #[test]
    fn an_oddly_built_configuration_is_not_called_private() {
        for serve in [json!([]), json!("x"), json!({ "Web": [] }), json!({ "AllowFunnel": true }), json!({ "TCP": 1 })]
        {
            assert!(!readable(&serve), "{serve}");
        }
        assert!(!readable(&json!({ "Foreground": { "a": { "AllowFunnel": ["x:443"] } } })));
        for serve in [Value::Null, json!({}), json!({ "Web": null, "TCP": {}, "ETag": "x", "New": 3 })] {
            assert!(readable(&serve), "{serve}");
        }
    }

    #[test]
    fn a_stop_ends_after_two_readings_in_a_row() {
        use Seen::*;
        let run = |mut stop: Stop, mut stopped: bool, seen: &[Seen]| {
            seen.iter().for_each(|s| stopped = stop.after(stopped, *s));
            (stopped, stop.holds())
        };
        let after = |seen: &[Seen]| run(Stop::default(), true, seen).0;
        assert!(after(&[Private]));
        assert!(!after(&[Private, Private]));
        assert!(after(&[Private, Public, Private]));
        assert!(after(&[Private, Unread, Private]), "unread breaks the row");
        assert!(after(&[Unread; 10]));
        assert!(run(Stop::default(), false, &[Public]).0);
        assert!(!run(Stop::default(), false, &[Unread]).0, "unread is not public");

        // Started again while stopped: still stopped. Otherwise until the first reading ends.
        assert_eq!(run(Stop::starting(), true, &[Unread]), (true, false));
        assert_eq!(run(Stop::starting(), true, &[Private]), (true, false));
        assert_eq!(run(Stop::starting(), true, &[Private, Private]), (false, false));
        assert_eq!(run(Stop::starting(), false, &[]), (false, true));
        assert_eq!(run(Stop::starting(), false, &[Unread]), (false, false));

        // Turned off and on: a single verdict, which an unread one is not.
        assert_eq!(run(Stop::turned_on(), true, &[Unread, Unread]), (true, true));
        assert_eq!(run(Stop::turned_on(), true, &[Private]), (false, false));
        assert_eq!(run(Stop::turned_on(), false, &[Public, Private]), (true, false));
    }
}
