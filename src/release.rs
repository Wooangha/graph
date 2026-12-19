//! The published GitHub releases of this app: which is the newest, and the SHA-256 GitHub
//! recorded for each file.

use std::io::Read as _;
use std::path::Path;

use anyhow::{Context as _, Result};
use serde_json::Value;
use sha2::{Digest as _, Sha256};

/// This build's version, without the tag's `v`.
pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

const REPO: &str = "Wooangha/graph";

/// The repositories whose release files the in-app update takes. The second is the name after the
/// rename (docs/wovi-rename-spec.md 1 and 6): GitHub then gives addresses under it.
pub const UPDATE_REPOS: [&str; 2] = ["Wooangha/graph", "Wooangha/wovi"];

/// Where the files of this build's own release are.
pub fn download_base() -> String {
    format!("https://github.com/{REPO}/releases/download/v{APP_VERSION}")
}

/// The API address of this build's own release.
pub fn own_release_api() -> String {
    format!("https://api.github.com/repos/{REPO}/releases/tags/v{APP_VERSION}")
}

/// The API address of the newest release (drafts and pre-releases are never "latest").
pub fn latest_release_api() -> String {
    format!("https://api.github.com/repos/{REPO}/releases/latest")
}

/// The page that shows the newest release.
#[cfg(feature = "gui")]
pub fn latest_release_page() -> String {
    format!("https://github.com/{REPO}/releases/latest")
}

/// The page of one release, `version` with or without its `v`: `바뀐 점 보기`
/// (docs/app-update-spec.md 2.4).
#[cfg_attr(not(feature = "gui"), allow(dead_code))]
pub fn release_page(version: &str) -> String {
    format!("https://github.com/{REPO}/releases/tag/v{}", version.trim().trim_start_matches('v'))
}

/// Arguments for `curl` to read one release from the API.
pub fn curl_args(api_url: &str) -> Vec<&str> {
    let accept = "Accept: application/vnd.github+json";
    vec!["-fsSL", "--connect-timeout", "8", "--max-time", "20", "-H", accept, "--", api_url]
}

/// `x.y.z` as numbers, with or without a `v`. `None` for anything else (`1.2`, `1.2.3-rc1`).
pub fn parse_version(v: &str) -> Option<[u64; 3]> {
    let mut parts = v.trim().trim_start_matches('v').split('.').map(|p| p.parse::<u64>().ok());
    let out = [parts.next()??, parts.next()??, parts.next()??];
    parts.next().is_none().then_some(out)
}

/// Whether `candidate` is a later version than `current`. False when either is not `x.y.z`.
pub fn is_newer(candidate: &str, current: &str) -> bool {
    matches!((parse_version(candidate), parse_version(current)), (Some(a), Some(b)) if a > b)
}

/// The SHA-256 (lowercase hex) GitHub recorded for the release file `name`.
pub fn sha256_of_asset(release_json: &str, name: &str) -> Option<String> {
    let v: Value = serde_json::from_str(release_json).ok()?;
    let asset = v["assets"].as_array()?.iter().find(|a| a["name"].as_str() == Some(name))?;
    let hex = asset["digest"].as_str()?.strip_prefix("sha256:")?.to_ascii_lowercase();
    is_sha256(&hex).then_some(hex)
}

/// Whether `s` is a SHA-256 in lowercase hex.
pub fn is_sha256(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// The SHA-256 of a file in lowercase hex.
pub fn file_sha256(path: &Path) -> Result<String> {
    let mut file = std::fs::File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    const ABC: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

    #[test]
    fn hashes_a_file() {
        let path = std::env::temp_dir().join(format!("aig-sha-{}", std::process::id()));
        std::fs::write(&path, b"abc").unwrap();
        let got = file_sha256(&path);
        std::fs::remove_file(&path).ok();
        assert_eq!(got.unwrap(), ABC);
        assert!(file_sha256(&path).is_err());
    }

    #[test]
    fn finds_the_digest_of_the_named_file_only() {
        let json = format!(
            r#"{{"tag_name":"v1.2.3","assets":[{{"name":"other","digest":"sha256:00"}},{{"name":"bin","digest":"sha256:{}"}},{{"name":"old","digest":null}}]}}"#,
            ABC.to_uppercase()
        );
        assert_eq!(sha256_of_asset(&json, "bin").as_deref(), Some(ABC));
        for name in ["other", "old", "missing"] {
            assert_eq!(sha256_of_asset(&json, name), None, "{name}");
        }
        assert_eq!(sha256_of_asset("not json", "bin"), None);
    }

    #[test]
    fn compares_versions_by_number() {
        assert!(is_newer("0.1.10", "0.1.9"));
        assert!(is_newer("v1.0.0", "0.9.9"));
        assert!(!is_newer("0.1.2", "0.1.2"));
        assert!(!is_newer("0.1.1", "0.1.2"));
        for odd in ["", "nightly", "1.2", "1.2.3.4", "1.2.3-rc1"] {
            assert!(!is_newer(odd, "0.0.1"), "{odd}");
        }
    }

    #[test]
    fn a_release_page_names_its_version() {
        let page = format!("https://github.com/{REPO}/releases/tag/v1.2.3");
        assert_eq!(release_page("1.2.3"), page);
        assert_eq!(release_page("v1.2.3"), page);
    }
}
