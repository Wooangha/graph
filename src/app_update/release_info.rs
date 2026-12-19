//! Reading `releases/latest` (docs/app-update-spec.md 3.1), choosing the file (3.2), the test feed
//! and the checks on the file's address.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::error::{Reason, UpdateError};
use super::platform::{Blocker, Platform, tool, tool_command};
use crate::release;

/// One file of a release as the API describes it; also `update.json`'s `asset` (6).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Asset {
    pub name: String,
    pub size: u64,
    /// As GitHub gives it: `sha256:<hex>`, or empty.
    pub digest: String,
    /// `browser_download_url`.
    pub url: String,
}

impl Asset {
    /// The SHA-256 in lowercase hex, when `digest` is `sha256:` and 64 hex digits.
    pub fn sha256(&self) -> Option<String> {
        let hex = self.digest.trim().strip_prefix("sha256:")?.to_ascii_lowercase();
        release::is_sha256(&hex).then_some(hex)
    }

    /// Whether the file can be taken: a SHA-256 and a size (3.2).
    pub fn usable(&self) -> bool {
        self.size > 0 && self.sha256().is_some()
    }
}

/// A release: its `x.y.z` (without `v`) and its files.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    pub version: String,
    pub assets: Vec<Asset>,
}

/// Reads the API's JSON. A tag that is not `x.y.z` is [`Reason::BadRelease`].
pub fn parse_release(json: &str) -> Result<Release, UpdateError> {
    let bad = |what: &str| UpdateError::new(Reason::BadRelease, what.to_string());
    let v: Value = serde_json::from_str(json).map_err(|e| bad(&format!("not JSON: {e}")))?;
    let tag = v["tag_name"].as_str().ok_or_else(|| bad("no tag_name"))?;
    let version = tag.trim().trim_start_matches('v').to_string();
    if release::parse_version(&version).is_none() {
        return Err(bad(&format!("the tag {tag:?} is not x.y.z")));
    }
    let assets = v["assets"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|a| Asset {
            name: a["name"].as_str().unwrap_or_default().to_string(),
            size: a["size"].as_u64().unwrap_or(0),
            digest: a["digest"].as_str().unwrap_or_default().to_string(),
            url: a["browser_download_url"].as_str().unwrap_or_default().to_string(),
        })
        .collect();
    Ok(Release { version, assets })
}

/// 3.2: the first of the build's names that is there with a SHA-256 and a size. `None` for a build
/// without app files, or while this PC's file is not (completely) uploaded yet.
pub fn pick_asset(platform: Platform, assets: &[Asset]) -> Option<Asset> {
    platform.asset_names().iter().find_map(|name| assets.iter().find(|a| a.name == *name && a.usable())).cloned()
}

/// Scheme, host and port of an `http(s)://` address.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Origin {
    pub scheme: String,
    pub host: String,
    pub port: u16,
}

/// The origin of an `http://` or `https://` address; `None` for anything else, or with a user name.
pub fn origin_of(url: &str) -> Option<Origin> {
    let (scheme, rest) = url.split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    let default_port = match scheme.as_str() {
        "http" => 80,
        "https" => 443,
        _ => return None,
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    let (host, port) = if let Some(rest) = authority.strip_prefix('[') {
        let (inside, after) = rest.split_once(']')?;
        let port = if after.is_empty() { default_port } else { after.strip_prefix(':')?.parse().ok()? };
        (format!("[{inside}]"), port)
    } else {
        match authority.split_once(':') {
            Some((host, port)) => (host.to_string(), port.parse().ok()?),
            None => (authority.to_string(), default_port),
        }
    };
    if host.is_empty() {
        return None;
    }
    Some(Origin { scheme, host: host.to_ascii_lowercase(), port })
}

/// Where releases are read from (3.1).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    /// `releases/latest` of this app's repository; files only from GitHub's release addresses.
    GitHub,
    /// The test feed: its JSON instead of GitHub's, files only from the same origin.
    Feed { url: String, origin: Origin },
}

/// The test feed's variables: the new name first, the old one when the new is missing or empty
/// (docs/wovi-rename-spec.md 3).
pub const FEED_VARS: [&str; 2] = ["WOVI_UPDATE_FEED", "AI_GRAPH_UPDATE_FEED"];

impl Source {
    /// From `WOVI_UPDATE_FEED` / `AI_GRAPH_UPDATE_FEED`. A feed elsewhere than this PC is ignored
    /// with a line in the app's log; one in use is logged too.
    pub fn from_env() -> Self {
        let values = FEED_VARS.map(|name| std::env::var(name).ok());
        let (source, note) = Self::from_values(values[0].clone(), values[1].clone());
        if let Some(note) = note {
            eprintln!("{note}");
        }
        source
    }

    /// [`Source::from_env`] without the environment: the source and the line to log, if any.
    pub fn from_values(new: Option<String>, old: Option<String>) -> (Self, Option<String>) {
        let Some(value) = [new, old].into_iter().flatten().map(|v| v.trim().to_string()).find(|v| !v.is_empty()) else {
            return (Source::GitHub, None);
        };
        match Self::feed(&value) {
            Some(source) => (source, Some(format!("업데이트: 시험용 피드를 읽어요: {value}"))),
            None => (
                Source::GitHub,
                Some(format!(
                    "업데이트: 시험용 피드 {value}는 이 PC(127.0.0.1, localhost)의 주소가 아니라 무시하고 GitHub를 읽어요"
                )),
            ),
        }
    }

    /// A feed at `url`, when it is on this PC (`127.0.0.1` or `localhost`).
    pub fn feed(url: &str) -> Option<Self> {
        let origin = origin_of(url)?;
        matches!(origin.host.as_str(), "127.0.0.1" | "localhost").then(|| Source::Feed { url: url.to_string(), origin })
    }

    /// The card adds ` · 시험용 피드` for these.
    pub fn is_feed(&self) -> bool {
        matches!(self, Source::Feed { .. })
    }

    /// What to read for the newest release.
    pub fn api_url(&self) -> String {
        match self {
            Source::GitHub => release::latest_release_api(),
            Source::Feed { url, .. } => url.clone(),
        }
    }

    /// Whether `asset` of release `version` may be downloaded from its address (3.2, 3.1).
    pub fn allows(&self, asset: &Asset, version: &str) -> bool {
        match self {
            Source::GitHub => release::UPDATE_REPOS.iter().any(|repo| {
                asset.url == format!("https://github.com/{repo}/releases/download/v{version}/{}", asset.name)
            }),
            Source::Feed { origin, .. } => origin_of(&asset.url).as_ref() == Some(origin),
        }
    }
}

/// What a check found, for the card's status line (2.1).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Check {
    /// Nothing newer than this app (`latest` may also be lower: never installed).
    UpToDate { latest: String },
    /// Newer, but this PC's file is not there yet (the Mac zips come later). Check again in 15 min.
    NotYet { version: String },
    /// Newer, but this app can't replace itself: `릴리스 보기`.
    CantHere { version: String, blocker: Blocker },
    /// Newer, and the file to take: `업데이트`.
    Available { version: String, asset: Asset },
}

/// Decides what a check means. `blocker` is [`super::update_blocker_now`]'s answer. A file address
/// that is not allowed is [`Reason::BadRelease`].
pub fn assess(
    release: &Release,
    current: &str,
    platform: Platform,
    blocker: Option<Blocker>,
    source: &Source,
) -> Result<Check, UpdateError> {
    let version = release.version.clone();
    if !release::is_newer(&version, current) {
        return Ok(Check::UpToDate { latest: version });
    }
    if let Some(blocker) = blocker {
        return Ok(Check::CantHere { version, blocker });
    }
    let Some(asset) = pick_asset(platform, &release.assets) else { return Ok(Check::NotYet { version }) };
    if !source.allows(&asset, &version) {
        return Err(UpdateError::new(Reason::BadRelease, format!("unexpected address {}", asset.url)));
    }
    Ok(Check::Available { version, asset })
}

/// The reason for a failed `curl`: its exit code and the `%{http_code}` it wrote. While checking,
/// 5xx is GitHub not answering and another 4xx a release that isn't there; while downloading, any
/// HTTP error other than 403/429 is a broken download (4.1).
pub fn curl_reason(exit: Option<i32>, http: Option<u16>, downloading: bool) -> Reason {
    match http {
        Some(403 | 429) => return Reason::GitHubRefused,
        Some(400..=499) if !downloading => return Reason::BadRelease,
        Some(500..=599) if !downloading => return Reason::GitHubRefused,
        Some(400..) => return Reason::Interrupted,
        _ => {}
    }
    match exit {
        // Could not resolve the proxy or host, could not connect, TLS handshake failed.
        Some(5 | 6 | 7 | 35) => Reason::Connect,
        Some(23) => Reason::DiskFull,
        _ if !downloading => Reason::Connect,
        _ => Reason::Interrupted,
    }
}

/// `-w '%{http_code}'` output: `None` for `000` (no answer) or anything unreadable.
pub fn parse_http_code(text: &str) -> Option<u16> {
    text.trim().parse::<u16>().ok().filter(|c| *c > 0)
}

/// Reads the newest release from `source` with this PC's `curl`. Blocks: call it off the UI thread.
pub fn fetch_release(source: &Source) -> Result<Release, UpdateError> {
    let url = source.api_url();
    let mut args = release::curl_args(&url);
    // `curl_args` ends with `-- <url>`. The status follows the body after a space (no newline in
    // an argument, for Windows' command line).
    let at = args.len() - 2;
    args.splice(at..at, ["-w", " %{http_code}"]);
    let mut cmd = tool_command(tool("curl"));
    cmd.args(&args);
    let out = cmd.output().map_err(|e| UpdateError::new(Reason::Connect, format!("running curl: {e}")))?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    let (body, code) = stdout.rsplit_once(' ').unwrap_or(("", &stdout));
    let http = parse_http_code(code);
    if !out.status.success() || !http.is_some_and(|c| (200..300).contains(&c)) {
        let detail = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(UpdateError::new(curl_reason(out.status.code(), http, false), format!("{url}: {detail}")));
    }
    parse_release(body)
}

#[cfg(test)]
mod tests {
    use super::super::platform::{Arch, Os};
    use super::*;

    const SHA: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
    const MAC_ARM: Platform = Platform { os: Os::Mac, arch: Arch::Arm64 };
    const MAC_X64: Platform = Platform { os: Os::Mac, arch: Arch::X86_64 };
    const WIN: Platform = Platform { os: Os::Windows, arch: Arch::X86_64 };
    const LINUX: Platform = Platform { os: Os::Other, arch: Arch::X86_64 };

    fn asset(name: &str) -> Asset {
        Asset {
            name: name.into(),
            size: 10,
            digest: format!("sha256:{SHA}"),
            url: format!("https://github.com/Wooangha/graph/releases/download/v9.0.0/{name}"),
        }
    }

    /// 8.2.
    #[test]
    fn picks_the_new_name_first_then_the_old_one() {
        let all: Vec<Asset> = [
            "wovi-desktop-macos-arm64.zip",
            "ai-graph-desktop-macos-arm64.zip",
            "wovi-desktop-macos-x86_64.zip",
            "ai-graph-desktop-macos-x86_64.zip",
            "wovi-desktop-windows-x86_64.zip",
            "ai-graph-desktop-windows-x86_64.zip",
            "wovi-linux-x86_64",
        ]
        .into_iter()
        .map(asset)
        .collect();
        let name = |p: Platform, assets: &[Asset]| pick_asset(p, assets).map(|a| a.name);
        assert_eq!(name(MAC_ARM, &all).as_deref(), Some("wovi-desktop-macos-arm64.zip"));
        assert_eq!(name(MAC_X64, &all).as_deref(), Some("wovi-desktop-macos-x86_64.zip"));
        assert_eq!(name(WIN, &all).as_deref(), Some("wovi-desktop-windows-x86_64.zip"));
        assert_eq!(name(LINUX, &all), None);
        assert_eq!(name(Platform { os: Os::Mac, arch: Arch::Other }, &all), None);

        let old: Vec<Asset> = all.iter().filter(|a| a.name.starts_with("ai-graph-")).cloned().collect();
        assert_eq!(name(MAC_ARM, &old).as_deref(), Some("ai-graph-desktop-macos-arm64.zip"));
        assert_eq!(name(WIN, &old).as_deref(), Some("ai-graph-desktop-windows-x86_64.zip"));
        assert_eq!(name(WIN, &[asset("wovi-linux-x86_64")]), None, "not there (yet)");

        let mut no_digest = asset("wovi-desktop-windows-x86_64.zip");
        no_digest.digest = String::new();
        let mut short_digest = asset("wovi-desktop-windows-x86_64.zip");
        short_digest.digest = "sha256:00".into();
        let mut empty = asset("wovi-desktop-windows-x86_64.zip");
        empty.size = 0;
        for bad in [no_digest, short_digest, empty] {
            assert_eq!(name(WIN, std::slice::from_ref(&bad)), None, "{bad:?}");
            // The old name, complete, is taken instead.
            let both = [bad.clone(), asset("ai-graph-desktop-windows-x86_64.zip")];
            assert_eq!(name(WIN, &both).as_deref(), Some("ai-graph-desktop-windows-x86_64.zip"));
        }
        let mut upper = asset("wovi-desktop-windows-x86_64.zip");
        upper.digest = format!("sha256:{}", SHA.to_uppercase());
        assert_eq!(upper.sha256().as_deref(), Some(SHA));
    }

    /// 8.3.
    #[test]
    fn reads_the_release_json_and_takes_files_only_from_the_release_addresses() {
        let json = format!(
            r#"{{"tag_name":"v9.0.0","assets":[{{"name":"wovi-desktop-windows-x86_64.zip","size":1234,
            "digest":"sha256:{SHA}","browser_download_url":"https://github.com/Wooangha/wovi/releases/download/v9.0.0/wovi-desktop-windows-x86_64.zip"}},
            {{"name":"x","digest":null}}]}}"#
        );
        let release = parse_release(&json).unwrap();
        assert_eq!(release.version, "9.0.0");
        let a = &release.assets[0];
        assert_eq!((a.size, a.sha256().as_deref()), (1234, Some(SHA)));
        assert_eq!(release.assets[1], Asset { name: "x".into(), ..Default::default() });
        assert_eq!(parse_release(r#"{"tag_name":"nightly"}"#).unwrap_err().reason, Reason::BadRelease);
        assert_eq!(parse_release(r#"{"message":"Not Found"}"#).unwrap_err().reason, Reason::BadRelease);
        assert_eq!(parse_release("<html>").unwrap_err().reason, Reason::BadRelease);

        let gh = Source::GitHub;
        let name = "wovi-desktop-windows-x86_64.zip";
        let with = |url: &str| Asset { url: url.into(), ..asset(name) };
        for repo in ["Wooangha/graph", "Wooangha/wovi"] {
            assert!(gh.allows(&with(&format!("https://github.com/{repo}/releases/download/v9.0.0/{name}")), "9.0.0"));
        }
        for url in [
            format!("https://github.com/someone/graph/releases/download/v9.0.0/{name}"),
            format!("https://github.com/Wooangha/graph/releases/download/v8.0.0/{name}"),
            "https://github.com/Wooangha/graph/releases/download/v9.0.0/other.zip".to_string(),
            format!("https://evil.example/Wooangha/graph/releases/download/v9.0.0/{name}"),
            format!("http://github.com/Wooangha/graph/releases/download/v9.0.0/{name}"),
            format!("https://github.com.evil.example/Wooangha/graph/releases/download/v9.0.0/{name}"),
        ] {
            assert!(!gh.allows(&with(&url), "9.0.0"), "{url}");
        }
        // A release whose file is elsewhere is not one to take.
        let mut odd = release.clone();
        odd.assets[0].url = format!("https://evil.example/{name}");
        assert_eq!(assess(&odd, "1.0.0", WIN, None, &gh).unwrap_err().reason, Reason::BadRelease);
    }

    /// 8.11d.
    #[test]
    fn a_feed_is_only_taken_on_this_pc_and_its_files_only_from_its_origin() {
        let (s, note) = Source::from_values(Some("http://127.0.0.1:8123/latest.json".into()), None);
        assert!(s.is_feed() && note.unwrap().contains("시험용 피드"));
        assert_eq!(s.api_url(), "http://127.0.0.1:8123/latest.json");
        let (s, _) = Source::from_values(Some(" ".into()), Some("https://localhost/feed".into()));
        assert!(s.is_feed(), "the old name when the new one is empty");
        let (s, _) = Source::from_values(Some("http://localhost:1/a".into()), Some("http://127.0.0.1:2/b".into()));
        assert_eq!(s.api_url(), "http://localhost:1/a", "the new name first");
        for elsewhere in [
            "http://example.com/feed",
            "http://127.0.0.2/feed",
            "http://user@127.0.0.1/feed",
            "file:///tmp/feed.json",
            "ftp://127.0.0.1/feed",
            "127.0.0.1:8000/feed",
            "http://localhost.example.com/feed",
        ] {
            let (s, note) = Source::from_values(Some(elsewhere.into()), None);
            assert_eq!(s, Source::GitHub, "{elsewhere}");
            assert!(note.unwrap().contains("무시"), "logged: {elsewhere}");
        }
        assert_eq!(Source::from_values(None, None), (Source::GitHub, None));

        let feed = Source::feed("http://127.0.0.1:8123/latest.json").unwrap();
        let name = "wovi-desktop-windows-x86_64.zip";
        let with = |url: &str| Asset { url: url.into(), ..asset(name) };
        assert!(feed.allows(&with("http://127.0.0.1:8123/files/anything.zip"), "9.0.0"));
        for other in [
            "http://127.0.0.1:8124/files/x.zip",
            "https://127.0.0.1:8123/files/x.zip",
            "http://localhost:8123/files/x.zip",
            "https://github.com/Wooangha/graph/releases/download/v9.0.0/wovi-desktop-windows-x86_64.zip",
        ] {
            assert!(!feed.allows(&with(other), "9.0.0"), "{other}");
        }
        assert_eq!(origin_of("http://LOCALHOST/x").unwrap().port, 80);
        assert_eq!(origin_of("https://[::1]:9/x").unwrap().host, "[::1]");
    }

    /// 8.1 and the card's states that come from a check.
    #[test]
    fn a_check_never_offers_the_same_or_a_lower_version() {
        let release = |v: &str| Release {
            version: v.into(),
            assets: vec![Asset {
                url: format!(
                    "https://github.com/Wooangha/graph/releases/download/v{v}/ai-graph-desktop-windows-x86_64.zip"
                ),
                ..asset("ai-graph-desktop-windows-x86_64.zip")
            }],
        };
        let gh = Source::GitHub;
        for v in ["1.2.3", "1.2.2", "0.9.9"] {
            assert_eq!(assess(&release(v), "1.2.3", WIN, None, &gh), Ok(Check::UpToDate { latest: v.into() }));
        }
        let Ok(Check::Available { version, asset }) = assess(&release("1.2.4"), "1.2.3", WIN, None, &gh) else {
            panic!()
        };
        assert_eq!((version.as_str(), asset.name.as_str()), ("1.2.4", "ai-graph-desktop-windows-x86_64.zip"));
        assert_eq!(
            assess(&release("1.2.4"), "1.2.3", MAC_ARM, None, &gh),
            Ok(Check::NotYet { version: "1.2.4".into() })
        );
        assert_eq!(
            assess(&release("1.2.4"), "1.2.3", LINUX, Some(Blocker::Unsupported), &gh),
            Ok(Check::CantHere { version: "1.2.4".into(), blocker: Blocker::Unsupported })
        );
    }

    /// 8.3a (the status half): 403 and 429 are GitHub refusing, other HTTP errors a broken download.
    #[test]
    fn curl_failures_are_split_into_the_reasons_of_table_5() {
        assert_eq!(curl_reason(Some(22), Some(403), true), Reason::GitHubRefused);
        assert_eq!(curl_reason(Some(22), Some(429), true), Reason::GitHubRefused);
        assert_eq!(curl_reason(Some(22), Some(404), true), Reason::Interrupted);
        assert_eq!(curl_reason(Some(22), Some(502), true), Reason::Interrupted);
        assert_eq!(curl_reason(Some(6), None, true), Reason::Connect);
        assert_eq!(curl_reason(Some(7), None, true), Reason::Connect);
        assert_eq!(curl_reason(Some(28), None, true), Reason::Interrupted);
        assert_eq!(curl_reason(Some(18), Some(200), true), Reason::Interrupted);
        assert_eq!(curl_reason(Some(23), Some(200), true), Reason::DiskFull);
        // Checking.
        assert_eq!(curl_reason(Some(22), Some(429), false), Reason::GitHubRefused);
        assert_eq!(curl_reason(Some(22), Some(503), false), Reason::GitHubRefused);
        assert_eq!(curl_reason(Some(22), Some(404), false), Reason::BadRelease);
        assert_eq!(curl_reason(Some(28), None, false), Reason::Connect);
        assert_eq!(parse_http_code("000"), None);
        assert_eq!(parse_http_code(" 200\n"), Some(200));
    }
}
