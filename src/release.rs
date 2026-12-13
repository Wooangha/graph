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

/// Where the files of this build's own release are.
pub fn download_base() -> String {
    format!("https://github.com/{REPO}/releases/download/v{APP_VERSION}")
}

/// The API address of this build's own release.
pub fn own_release_api() -> String {
    format!("https://api.github.com/repos/{REPO}/releases/tags/v{APP_VERSION}")
}

/// The API address of the newest release (drafts and pre-releases are never "latest").
#[cfg(feature = "gui")]
pub fn latest_release_api() -> String {
    format!("https://api.github.com/repos/{REPO}/releases/latest")
}

/// The page that shows the newest release.
#[cfg(feature = "gui")]
pub fn latest_release_page() -> String {
    format!("https://github.com/{REPO}/releases/latest")
}

/// Arguments for `curl` to read one release from the API.
pub fn curl_args(api_url: &str) -> Vec<&str> {
    let accept = "Accept: application/vnd.github+json";
    vec!["-fsSL", "--connect-timeout", "8", "--max-time", "20", "-H", accept, "--", api_url]
}

/// Reads `url` with the system's `curl`. Blocks; call it off the UI thread.
#[cfg(feature = "gui")]
pub fn fetch(url: &str) -> Result<String> {
    let mut cmd = std::process::Command::new("curl");
    cmd.args(curl_args(url)).stdin(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let out = cmd.output().context("running curl")?;
    if !out.status.success() {
        anyhow::bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8(out.stdout)?)
}

/// The version of a release the API described, without the `v`.
#[cfg(feature = "gui")]
pub fn version_of(release_json: &str) -> Option<String> {
    let v: Value = serde_json::from_str(release_json).ok()?;
    let version = v["tag_name"].as_str()?.trim().trim_start_matches('v').to_string();
    parse_version(&version).map(|_| version)
}

#[cfg(feature = "gui")]
fn parse_version(v: &str) -> Option<[u64; 3]> {
    let mut parts = v.trim().trim_start_matches('v').split('.').map(|p| p.parse::<u64>().ok());
    let out = [parts.next()??, parts.next()??, parts.next()??];
    parts.next().is_none().then_some(out)
}

/// Whether `candidate` is a later version than `current`. False when either is not `x.y.z`.
#[cfg(feature = "gui")]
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

    #[cfg(feature = "gui")]
    #[test]
    fn compares_versions_by_number() {
        assert!(is_newer("0.1.10", "0.1.9"));
        assert!(is_newer("v1.0.0", "0.9.9"));
        assert!(!is_newer("0.1.2", "0.1.2"));
        assert!(!is_newer("0.1.1", "0.1.2"));
        for odd in ["", "nightly", "1.2", "1.2.3.4", "1.2.3-rc1"] {
            assert!(!is_newer(odd, "0.0.1"), "{odd}");
        }
        assert_eq!(version_of(r#"{"tag_name":"v0.1.3"}"#).as_deref(), Some("0.1.3"));
        assert_eq!(version_of(r#"{"tag_name":"nightly"}"#), None);
        assert_eq!(version_of(r#"{"message":"rate limited"}"#), None);
    }
}
