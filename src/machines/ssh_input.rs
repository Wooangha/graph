//! Parse pasted SSH connection inputs and inspect local SSH configuration without executing it.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(not(feature = "gui"), allow(dead_code))]
pub struct ParsedSshInput {
    pub target: String,
    pub ssh_port: Option<u16>,
    pub identity_file: Option<String>,
    pub proxy_jump: Option<String>,
}

/// Accepts a destination, an SSH URI, or a pasted `ssh` command. This never runs the input.
#[cfg_attr(not(feature = "gui"), allow(dead_code))]
pub fn parse_ssh_input(raw: &str) -> ParsedSshInput {
    let (tokens, complete) = tokenize(raw.trim(), false);
    if !complete {
        return invalid_input(raw);
    }
    let is_command = tokens.first().is_some_and(|token| is_ssh_executable(token));
    if !is_command && tokens.len() != 1 {
        return invalid_input(raw);
    }
    let start = usize::from(is_command);
    let mut result = ParsedSshInput::default();
    let mut user = None;
    let mut destination = None;
    let mut options = true;
    let mut invalid = false;
    let mut index = start;
    while index < tokens.len() {
        let token = &tokens[index];
        if options && token == "--" {
            options = false;
            index += 1;
            continue;
        }
        if options && token.starts_with('-') && token != "-" {
            let flags = &token[1..];
            let flags = flags.char_indices().peekable();
            for (offset, flag) in flags {
                if !"BbcDEeFIiJLlmOopPQRSWw".contains(flag) {
                    invalid |= !"46AaCfGgKkMNnqsTtVvXxYy".contains(flag);
                    continue;
                }
                let value_offset = offset + flag.len_utf8();
                let attached = &token[1 + value_offset..];
                let value = if attached.is_empty() {
                    index += 1;
                    tokens.get(index).map(String::as_str)
                } else {
                    Some(attached)
                };
                match (flag, value) {
                    ('p', Some(value)) if result.ssh_port.is_none() => {
                        result.ssh_port = value.parse::<u16>().ok().filter(|&port| port != 0);
                        invalid |= result.ssh_port.is_none();
                    }
                    ('i', Some(value)) if result.identity_file.is_none() => {
                        if value.is_empty() {
                            invalid = true;
                        } else {
                            result.identity_file = Some(value.to_string());
                        }
                    }
                    ('J', Some(value)) if result.proxy_jump.is_none() => {
                        if value.is_empty() {
                            invalid = true;
                        } else {
                            result.proxy_jump = Some(value.to_string());
                        }
                    }
                    ('l', Some(value)) if user.is_none() => {
                        if value.is_empty() {
                            invalid = true;
                        } else {
                            user = Some(value.to_string());
                        }
                    }
                    (_, None) => invalid = true,
                    _ => {}
                }
                // An option that takes a value consumes the remainder of its cluster.
                break;
            }
        } else if destination.is_none() {
            let address = strip_ssh_uri(token);
            let (target, port) = super::parse_ssh_target(address);
            if result.ssh_port.is_none() {
                result.ssh_port = port;
            }
            let host = if let Some((destination_user, host)) = target.rsplit_once('@') {
                if user.is_none() {
                    user = Some(destination_user.to_string());
                }
                host.to_string()
            } else {
                target
            };
            destination = Some(host);
        } else {
            // Everything after the first remote-command word belongs to that command.
            break;
        }
        index += 1;
    }
    if invalid {
        return invalid_input(raw);
    }
    if let Some(host) = destination {
        result.target = user.map_or(host.clone(), |user| format!("{user}@{host}"));
    }
    result
}

fn invalid_input(raw: &str) -> ParsedSshInput {
    // Invalid pasted commands keep their whitespace/flags for normal target validation.
    let raw = raw.trim();
    let target = if raw.starts_with('-') || raw.chars().any(|ch| ch.is_whitespace() || ch.is_control()) {
        raw.to_string()
    } else {
        String::new()
    };
    ParsedSshInput { target, ..Default::default() }
}

fn strip_ssh_uri(token: &str) -> &str {
    if token.get(..6).is_some_and(|prefix| prefix.eq_ignore_ascii_case("ssh://")) {
        token[6..].trim_end_matches('/')
    } else {
        token
    }
}

fn is_ssh_executable(token: &str) -> bool {
    if token.get(..6).is_some_and(|prefix| prefix.eq_ignore_ascii_case("ssh://")) {
        return false;
    }
    let name = token.rsplit(['/', '\\']).next().unwrap_or(token);
    name.eq_ignore_ascii_case("ssh") || name.eq_ignore_ascii_case("ssh.exe")
}

/// Retains Windows backslashes, including UNC paths. Only unquoted backslash-space is
/// interpreted as an escape; SSH config additionally recognizes comments outside quotes.
fn tokenize(raw: &str, comments: bool) -> (Vec<String>, bool) {
    let mut tokens = Vec::new();
    let mut token = String::new();
    let mut started = false;
    let mut quote = None;
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        if quote == Some(ch) {
            quote = None;
        } else if quote.is_none() && matches!(ch, '\'' | '"') {
            started = true;
            quote = Some(ch);
        } else if quote.is_none() && comments && ch == '#' {
            break;
        } else if quote.is_none() && ch == '\\' && chars.peek().is_some_and(|next| next.is_whitespace()) {
            started = true;
            token.push(chars.next().unwrap());
        } else if quote.is_none() && ch.is_whitespace() {
            if started {
                tokens.push(std::mem::take(&mut token));
                started = false;
            }
        } else {
            started = true;
            token.push(ch);
        }
    }
    if started {
        tokens.push(token);
    }
    (tokens, quote.is_none())
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(not(feature = "gui"), allow(dead_code))]
pub struct SshConfigEntry {
    pub alias: String,
    pub hostname: Option<String>,
    pub user: Option<String>,
    pub port: Option<u16>,
    pub identity_file: Option<String>,
    pub proxy_jump: Option<String>,
}

pub fn ssh_config_entries() -> Vec<SshConfigEntry> {
    let Some(dir) = ssh_directory() else { return Vec::new() };
    let Ok(contents) = std::fs::read_to_string(dir.join("config")) else { return Vec::new() };
    parse_ssh_config_from_dir(&contents, Some(&dir), 0)
}

#[cfg(test)]
pub(super) fn parse_ssh_config_hosts(contents: &str) -> Vec<String> {
    parse_ssh_config(contents).into_iter().map(|entry| entry.alias).collect()
}

pub(crate) fn expand_tilde(raw: &str) -> PathBuf {
    let trimmed = raw.trim();
    if (trimmed == "~" || trimmed.starts_with("~/") || trimmed.starts_with("~\\"))
        && let Some(home) = home_directory()
    {
        return if trimmed == "~" { home } else { home.join(&trimmed[2..]) };
    }
    PathBuf::from(trimmed)
}

fn home_directory() -> Option<PathBuf> {
    #[cfg(windows)]
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"));
    #[cfg(not(windows))]
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
    home.filter(|v| !v.is_empty()).map(PathBuf::from)
}

#[derive(Default)]
struct ConfigValues {
    hostname: Option<String>,
    user: Option<String>,
    port: Option<u16>,
    identity_files: Vec<String>,
    /// `Some(None)` represents an explicit `ProxyJump none` that blocks fallback `Host *` rules.
    proxy_jump: Option<Option<String>>,
}

struct ConfigBlock {
    patterns: Vec<String>,
    values: ConfigValues,
}

#[cfg(test)]
fn parse_ssh_config(contents: &str) -> Vec<SshConfigEntry> {
    parse_ssh_config_from_dir(contents, None, 0)
}

fn expand_include_paths(pattern: &str, base_dir: &Path) -> Vec<PathBuf> {
    let expanded = expand_tilde(pattern);
    let full = if expanded.is_absolute() { expanded } else { base_dir.join(expanded) };
    let Some(file_pat) = full.file_name().and_then(|n| n.to_str()) else { return Vec::new() };
    if !file_pat.contains(['*', '?']) {
        return full.is_file().then_some(full).into_iter().collect();
    }
    let Some(parent) = full.parent() else { return Vec::new() };
    let mut matches: Vec<PathBuf> = std::fs::read_dir(parent)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.is_file() && p.file_name().and_then(|n| n.to_str()).is_some_and(|n| wildcard_matches(file_pat, n))
        })
        .collect();
    matches.sort();
    matches
}

fn parse_ssh_config_into(
    contents: &str,
    base_dir: Option<&Path>,
    depth: usize,
    blocks: &mut Vec<ConfigBlock>,
    aliases: &mut Vec<String>,
    seen: &mut HashSet<String>,
) {
    let mut active = Some(0usize);
    for line in contents.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let boundary = line.find(|ch: char| ch.is_whitespace() || ch == '=').unwrap_or(line.len());
        let directive = &line[..boundary];
        let rest = line[boundary..].trim_start().trim_start_matches('=').trim_start();
        let (values, complete) = tokenize(rest, true);
        if !complete {
            if directive.eq_ignore_ascii_case("host") || directive.eq_ignore_ascii_case("match") {
                active = None;
            }
            continue;
        }
        if directive.eq_ignore_ascii_case("include") {
            if depth < 4
                && let Some(dir) = base_dir
            {
                for pat in &values {
                    for inc_path in expand_include_paths(pat, dir) {
                        if let Ok(inc_contents) = std::fs::read_to_string(&inc_path) {
                            parse_ssh_config_into(&inc_contents, base_dir, depth + 1, blocks, aliases, seen);
                        }
                    }
                }
            }
            continue;
        }
        if directive.eq_ignore_ascii_case("host") {
            for alias in &values {
                if concrete_alias(alias) && seen.insert(alias.to_ascii_lowercase()) {
                    aliases.push(alias.clone());
                }
            }
            blocks.push(ConfigBlock { patterns: values, values: ConfigValues::default() });
            active = Some(blocks.len() - 1);
        } else if directive.eq_ignore_ascii_case("match") {
            // Match expressions are dynamic; their properties must not leak into Host blocks.
            active = None;
        } else if let Some(block) = active.and_then(|index| blocks.get_mut(index))
            && let Some(value) = values.into_iter().next().filter(|value| !value.is_empty())
        {
            let properties = &mut block.values;
            if directive.eq_ignore_ascii_case("hostname") {
                properties.hostname.get_or_insert(value);
            } else if directive.eq_ignore_ascii_case("user") {
                properties.user.get_or_insert(value);
            } else if directive.eq_ignore_ascii_case("port") {
                if let Ok(port) = value.parse::<u16>()
                    && port != 0
                {
                    properties.port.get_or_insert(port);
                }
            } else if directive.eq_ignore_ascii_case("identityfile") {
                if !properties.identity_files.contains(&value) {
                    properties.identity_files.push(value);
                }
            } else if directive.eq_ignore_ascii_case("proxyjump") {
                let resolved = (!value.eq_ignore_ascii_case("none")).then_some(value);
                properties.proxy_jump.get_or_insert(resolved);
            }
        }
    }
}

fn parse_ssh_config_from_dir(contents: &str, base_dir: Option<&Path>, depth: usize) -> Vec<SshConfigEntry> {
    let mut blocks = vec![ConfigBlock { patterns: vec!["*".into()], values: ConfigValues::default() }];
    let mut aliases = Vec::new();
    let mut seen = HashSet::new();
    parse_ssh_config_into(contents, base_dir, depth, &mut blocks, &mut aliases, &mut seen);
    aliases
        .into_iter()
        .map(|alias| {
            let mut entry = SshConfigEntry { alias, ..Default::default() };
            let mut identity_candidates: Vec<String> = Vec::new();
            let mut proxy_jump: Option<Option<String>> = None;
            for block in &blocks {
                if host_patterns_match(&block.patterns, &entry.alias) {
                    let properties = &block.values;
                    entry.hostname = entry.hostname.or_else(|| properties.hostname.clone());
                    entry.user = entry.user.or_else(|| properties.user.clone());
                    entry.port = entry.port.or(properties.port);
                    for id in &properties.identity_files {
                        if !identity_candidates.contains(id) {
                            identity_candidates.push(id.clone());
                        }
                    }
                    if proxy_jump.is_none() {
                        proxy_jump = properties.proxy_jump.clone();
                    }
                }
            }
            // Prefer the first IdentityFile that actually exists on disk, falling back to the first declared.
            entry.identity_file = identity_candidates
                .iter()
                .find(|p| expand_tilde(p).is_file())
                .cloned()
                .or_else(|| identity_candidates.into_iter().next());
            entry.proxy_jump = proxy_jump.flatten();
            entry
        })
        .collect()
}

fn concrete_alias(alias: &str) -> bool {
    !alias.is_empty()
        && !alias.starts_with('-')
        && !alias.contains(['*', '?', '!'])
        && !alias.chars().any(|ch| ch.is_whitespace() || ch.is_control())
}

fn host_patterns_match(patterns: &[String], alias: &str) -> bool {
    let mut positive = false;
    for pattern in patterns {
        if let Some(negated) = pattern.strip_prefix('!') {
            if wildcard_matches(negated, alias) {
                return false;
            }
        } else if wildcard_matches(pattern, alias) {
            positive = true;
        }
    }
    positive
}

fn wildcard_matches(pattern: &str, value: &str) -> bool {
    let pattern: Vec<_> = pattern.to_lowercase().chars().collect();
    let value: Vec<_> = value.to_lowercase().chars().collect();
    let (mut p, mut v, mut star, mut retry) = (0, 0, None, 0);
    while v < value.len() {
        if p < pattern.len() && (pattern[p] == '?' || pattern[p] == value[v]) {
            p += 1;
            v += 1;
        } else if p < pattern.len() && pattern[p] == '*' {
            star = Some(p);
            p += 1;
            retry = v;
        } else if let Some(previous_star) = star {
            retry += 1;
            v = retry;
            p = previous_star + 1;
        } else {
            return false;
        }
    }
    while p < pattern.len() && pattern[p] == '*' {
        p += 1;
    }
    p == pattern.len()
}

fn ssh_directory() -> Option<PathBuf> {
    #[cfg(windows)]
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"));
    #[cfg(not(windows))]
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
    home.map(|path| PathBuf::from(path).join(".ssh"))
}

/// Lists private-key candidates without reading key contents or contacting an SSH agent.
#[cfg_attr(not(feature = "gui"), allow(dead_code))]
pub fn local_ssh_keys() -> Vec<PathBuf> {
    ssh_directory().map(|directory| keys_in_directory(&directory)).unwrap_or_default()
}

fn keys_in_directory(directory: &Path) -> Vec<PathBuf> {
    let mut files: Vec<_> = std::fs::read_dir(directory)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_file() && path.file_name().and_then(|name| name.to_str()).is_some_and(key_candidate))
        .collect();
    files.sort_by(|left, right| {
        let left = left.file_name().unwrap().to_string_lossy();
        let right = right.file_name().unwrap().to_string_lossy();
        key_priority(&left)
            .cmp(&key_priority(&right))
            .then_with(|| left.to_lowercase().cmp(&right.to_lowercase()))
            .then_with(|| left.cmp(&right))
    });
    files
}

fn key_candidate(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    !name.starts_with('.')
        && !lower.ends_with(".pub")
        && !lower.starts_with("known_hosts")
        && lower != "config"
        && !lower.starts_with("authorized_keys")
        && !lower.starts_with("agent")
}

fn key_priority(name: &str) -> usize {
    match name.to_ascii_lowercase().as_str() {
        "id_ed25519" => 0,
        "id_rsa" => 1,
        "id_ecdsa" => 2,
        "id_dsa" => 3,
        "identity" => 4,
        _ => 5,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_DIRECTORY: AtomicU64 = AtomicU64::new(0);

    struct TestDir(PathBuf);

    impl TestDir {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "aig-ssh-input-{}-{}",
                std::process::id(),
                NEXT_DIRECTORY.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.0).ok();
        }
    }

    fn parsed(target: &str, port: Option<u16>, identity: Option<&str>) -> ParsedSshInput {
        ParsedSshInput {
            target: target.into(),
            ssh_port: port,
            identity_file: identity.map(String::from),
            proxy_jump: None,
        }
    }

    #[test]
    fn destinations_and_ssh_uris_keep_aliases_and_ipv6() {
        for (input, target, port) in [
            (" workbox ", "workbox", None),
            ("alice@example.com:2222", "alice@example.com", Some(2222)),
            ("ssh://alice@example.com:2222/", "alice@example.com", Some(2222)),
            ("SSH://workbox/", "workbox", None),
            ("ssh://ssh", "ssh", None),
            ("ssh://alice@[2001:db8::1]:2200/", "alice@[2001:db8::1]", Some(2200)),
            ("alice@[fe80::1%eth0]:2222", "alice@[fe80::1%eth0]", Some(2222)),
            ("alice@2001:db8::1", "alice@2001:db8::1", None),
            ("::1", "::1", None),
            ("\"alice@host:2222\"", "alice@host", Some(2222)),
        ] {
            assert_eq!(parse_ssh_input(input), parsed(target, port, None), "{input}");
        }
        assert_eq!(parse_ssh_input(""), ParsedSshInput::default());
        assert_eq!(parse_ssh_input("ssh"), ParsedSshInput::default());
        assert_eq!(parse_ssh_input("ssh:///"), ParsedSshInput::default());
    }

    #[test]
    fn full_commands_preserve_quoted_windows_and_unc_key_paths() {
        let input =
            r#""C:\Windows\System32\OpenSSH\ssh.exe" -vC -p2222 -lalice -i "C:\Users\A B\.ssh\id_ed25519" prod"#;
        assert_eq!(parse_ssh_input(input), parsed("alice@prod", Some(2222), Some(r"C:\Users\A B\.ssh\id_ed25519")));
        let input = r#"SSH.EXE prod -p 2200 -i "\\server\keys\private key" -l bob"#;
        assert_eq!(parse_ssh_input(input), parsed("bob@prod", Some(2200), Some(r"\\server\keys\private key")));
        assert_eq!(parse_ssh_input(r#"ssh -i "C:\keys\" box"#), parsed("box", None, Some(r"C:\keys\")));
        assert_eq!(parse_ssh_input(r"ssh -i ~/.ssh/my\ key box"), parsed("box", None, Some("~/.ssh/my key")));
    }

    #[test]
    fn ignored_options_consume_operands_without_mistaking_them_for_destinations() {
        let input = r#"ssh -N -T -C -vv -o 'ProxyCommand=ssh -W %h:%p jump' -L8080:db:5432 -R 80:localhost:80 -J jump -F "C:\SSH config" workbox"#;
        assert_eq!(
            parse_ssh_input(input),
            ParsedSshInput { proxy_jump: Some("jump".into()), ..parsed("workbox", None, None) }
        );
        for flag in
            ["-B", "-b", "-c", "-D", "-E", "-e", "-F", "-I", "-L", "-m", "-O", "-o", "-P", "-Q", "-R", "-S", "-W", "-w"]
        {
            assert_eq!(
                parse_ssh_input(&format!("ssh {flag} ignored workbox")),
                parsed("workbox", None, None),
                "{flag}"
            );
        }
        assert_eq!(
            parse_ssh_input("ssh -J bastion workbox"),
            ParsedSshInput { proxy_jump: Some("bastion".into()), ..parsed("workbox", None, None) }
        );
        assert_eq!(parse_ssh_input("ssh -vp2222 workbox"), parsed("workbox", Some(2222), None));
        assert_eq!(parse_ssh_input("ssh workbox -o BatchMode=yes -p2200"), parsed("workbox", Some(2200), None));
    }

    #[test]
    fn connection_options_stop_at_remote_command_or_option_terminator() {
        assert_eq!(parse_ssh_input("ssh host echo -p 9999 -i arbitrary"), parsed("host", None, None));
        assert_eq!(parse_ssh_input("ssh -- host -p 9999"), parsed("host", None, None));
        assert_eq!(parse_ssh_input("ssh -p2200 -- alice@host"), parsed("alice@host", Some(2200), None));
        assert_eq!(parse_ssh_input("ssh host echo $(touch /tmp/not-executed)"), parsed("host", None, None));
        for input in ["bad target", "alice@host extra", "workbox -p2200", "ssh://host:2222/ extra"] {
            assert_eq!(
                parse_ssh_input(input),
                parsed(input, None, None),
                "plain destinations must not silently ignore words: {input}"
            );
        }
    }

    #[test]
    fn first_obtained_user_port_and_identity_are_preserved() {
        assert_eq!(
            parse_ssh_input("ssh -p2200 -l bob alice@host:2222 -p2300 -lcharlie"),
            parsed("bob@host", Some(2200), None)
        );
        assert_eq!(parse_ssh_input("ssh alice@host:2222 -p2300 -lbob"), parsed("alice@host", Some(2222), None));
        assert_eq!(
            parse_ssh_input("ssh host -p2222 -p0 -i first -i second"),
            parsed("host", Some(2222), Some("first"))
        );
        assert_eq!(parse_ssh_input("ssh -p2200 ssh://alice@host:2222/"), parsed("alice@host", Some(2200), None));
    }

    #[test]
    fn malformed_inputs_cannot_silently_connect_with_default_options() {
        for input in [
            "ssh -p0 host",
            "ssh -p65536 host",
            "ssh -pwrong host",
            "ssh -p",
            "ssh -i",
            "ssh -L",
            "ssh -z host",
            "ssh -l '' host",
            "ssh -i \"unterminated host",
            "\"unterminated",
        ] {
            let result = parse_ssh_input(input);
            assert!(
                result.target.is_empty()
                    || result.target.starts_with('-')
                    || result.target.chars().any(char::is_whitespace),
                "{input}: {result:?}"
            );
            assert_eq!(result.ssh_port, None);
            assert_eq!(result.identity_file, None);
        }
        assert_eq!(parse_ssh_input("host:invalid"), parsed("host:invalid", None, None));
    }

    #[test]
    fn config_parses_properties_equals_case_quotes_comments_and_aliases() {
        let config = r#"
# Host ignored
hOsT = Work home *.corp !private dev?
  HostName = real.example
  USER="alice"
  Port = 2222
  IdentityFile "C:\keys with spaces\my # key" # comment
  User ignored-second-user
Host work backup # comment
  HostName backup.example
Host="quoted" 'another'
  IdentityFile ~/.ssh/id_ed25519
"#;
        let entries = parse_ssh_config(config);
        assert_eq!(
            entries.iter().map(|entry| entry.alias.as_str()).collect::<Vec<_>>(),
            ["Work", "home", "backup", "quoted", "another"]
        );
        assert_eq!(
            entries[0],
            SshConfigEntry {
                alias: "Work".into(),
                hostname: Some("real.example".into()),
                user: Some("alice".into()),
                port: Some(2222),
                identity_file: Some(r"C:\keys with spaces\my # key".into()),
                proxy_jump: None
            }
        );
        assert_eq!(entries[1].hostname.as_deref(), Some("real.example"));
        assert_eq!(entries[2].hostname.as_deref(), Some("backup.example"));
        assert_eq!(entries[3].identity_file.as_deref(), Some("~/.ssh/id_ed25519"));
        assert_eq!(entries[4].identity_file.as_deref(), Some("~/.ssh/id_ed25519"));
    }

    #[test]
    fn config_defaults_and_negated_patterns_follow_file_order() {
        let config = "Port 2022\nHost * !prod\n User default\nHost ?ev\n IdentityFile first-key\nHost prod\n User release\n Port 2222\nHost dev\n User overridden\n IdentityFile second-key\nHost other\n User also-overridden\n";
        let entries = parse_ssh_config(config);
        assert_eq!(entries.iter().map(|entry| entry.alias.as_str()).collect::<Vec<_>>(), ["prod", "dev", "other"]);
        assert_eq!(entries[0].user.as_deref(), Some("release"));
        assert_eq!(entries[1].user.as_deref(), Some("default"));
        assert_eq!(entries[2].user.as_deref(), Some("default"));
        assert!(entries.iter().all(|entry| entry.port == Some(2022)));
        assert_eq!(entries[1].identity_file.as_deref(), Some("first-key"));
        assert!(wildcard_matches("a*b?", "A-long-Bx"));
        assert!(!wildcard_matches("a*b?", "ab"));
    }

    #[test]
    fn match_and_malformed_host_blocks_do_not_leak_properties() {
        let config = "Host before\n User alice\nMatch exec test\n IdentityFile ignored\n User ignored\nHost after\n Port invalid\n Port 2200\nHost \"broken\n IdentityFile also-ignored\nHost final\n User bob\n";
        let entries = parse_ssh_config(config);
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].user.as_deref(), Some("alice"));
        assert_eq!(entries[0].identity_file, None);
        assert_eq!(entries[1].port, Some(2200));
        assert_eq!(entries[1].identity_file, None);
        assert_eq!(entries[2].user.as_deref(), Some("bob"));
        assert!(parse_ssh_config("Host * !foo ?.corp\n User no-alias\n").is_empty());
    }

    #[test]
    fn old_host_listing_contract_remains_compatible() {
        let config = "# Host ignored\nHost work home *.corp !private dev?\n  HostName actual.example\nHost work backup # comment\nhOsT=\"quoted\" 'another'\nHost *\nMatch host other\nHost \"invalid alias\"\n";
        assert_eq!(parse_ssh_config_hosts(config), vec!["work", "home", "backup", "quoted", "another"]);
    }

    #[test]
    fn key_candidates_exclude_metadata_and_prefer_standard_names_then_custom_names() {
        let dir = TestDir::new();
        for name in [
            "z_custom.key",
            "a_custom.pem",
            "id_rsa",
            "id_ed25519",
            "id_ecdsa",
            "id_dsa",
            "identity",
            "known_hosts",
            "known_hosts.old",
            "config",
            "authorized_keys",
            "authorized_keys2",
            "agent.sock",
            "AGENT-other",
            "foo.pub",
            "OTHER.PUB",
            ".hidden",
            "README",
        ] {
            std::fs::write(dir.0.join(name), b"").unwrap();
        }
        std::fs::create_dir(dir.0.join("directory-key")).unwrap();
        let names: Vec<_> = keys_in_directory(&dir.0)
            .into_iter()
            .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            names,
            ["id_ed25519", "id_rsa", "id_ecdsa", "id_dsa", "identity", "a_custom.pem", "README", "z_custom.key"]
        );
        assert!(keys_in_directory(&dir.0.join("missing")).is_empty());
    }

    #[test]
    fn config_supports_include_proxyjump_none_and_existing_identity_preference() {
        let dir = TestDir::new();
        let conf_d = dir.0.join("config.d");
        std::fs::create_dir_all(&conf_d).unwrap();
        let real_key = dir.0.join("real_key");
        std::fs::write(&real_key, "key").unwrap();
        std::fs::write(
            conf_d.join("work.conf"),
            format!(
                "Host direct\n  HostName direct.example\n  ProxyJump none\n  IdentityFile /nonexistent/missing_key\n  IdentityFile {}\n",
                real_key.display()
            ),
        )
        .unwrap();
        let root_cfg = "Include config.d/*.conf\nHost *\n  ProxyJump bastion\n";
        let entries = parse_ssh_config_from_dir(root_cfg, Some(&dir.0), 0);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].alias, "direct");
        assert_eq!(entries[0].proxy_jump, None, "ProxyJump none must override Host *");
        assert_eq!(entries[0].identity_file.as_deref(), Some(real_key.to_string_lossy().as_ref()));
    }
}
