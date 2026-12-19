//! The app's version against a remote backend's (docs/app-update-spec.md 7): a remote that is newer
//! is never put back to the app's version.

use crate::release;

/// What the remote backend card offers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RemoteAction {
    /// Nothing to show.
    None,
    /// `원격 데몬 업데이트 & 재시작`, as before.
    UpdateRemote,
    /// The remote is newer: the AMBER line and `앱 업데이트` (to the app update card, which checks
    /// now). No remote update button.
    UpdateApp { remote: String },
    /// A version that is not `x.y.z`: the MUTED line, no button.
    Incomparable { remote: String },
}

impl RemoteAction {
    /// The card's line for `UpdateApp` and `Incomparable`; `app` is this app's version.
    pub fn note(&self, app: &str) -> Option<String> {
        match self {
            RemoteAction::UpdateApp { remote } => {
                Some(format!("원격 백엔드(v{remote})가 이 앱(v{app})보다 새 버전이에요. 앱을 업데이트해 주세요."))
            }
            RemoteAction::Incomparable { remote } => {
                Some(format!("원격 v{remote} · 이 앱 v{app}. 버전을 비교할 수 없어서 원격을 바꾸지 않아요."))
            }
            RemoteAction::None | RemoteAction::UpdateRemote => None,
        }
    }

    /// Whether replacing the remote backend is allowed: also the check `update_remote_daemon`
    /// repeats before it installs.
    pub fn updates_remote(&self) -> bool {
        *self == RemoteAction::UpdateRemote
    }
}

/// Table 7. `remote` is the running backend's version (`/api/ping`'s `app_version` first, which
/// `machines::bootstrap_with_options` puts in `ConnectInfo.app_version`); empty when unknown.
pub fn remote_action(remote: &str, app: &str, proto_mismatch: bool) -> RemoteAction {
    let remote = remote.trim();
    if remote.is_empty() {
        return if proto_mismatch { RemoteAction::UpdateRemote } else { RemoteAction::None };
    }
    let (Some(r), Some(a)) = (release::parse_version(remote), release::parse_version(app)) else {
        return RemoteAction::Incomparable { remote: remote.trim_start_matches('v').to_string() };
    };
    match r.cmp(&a) {
        std::cmp::Ordering::Greater => RemoteAction::UpdateApp { remote: remote.trim_start_matches('v').to_string() },
        std::cmp::Ordering::Less => RemoteAction::UpdateRemote,
        std::cmp::Ordering::Equal if proto_mismatch => RemoteAction::UpdateRemote,
        std::cmp::Ordering::Equal => RemoteAction::None,
    }
}

/// `ai-graph machine install`'s check (7): with `--from` the user chose the file; otherwise a newer
/// installed version is not overwritten. `installed` is what `connect-info --json` said, `None`
/// when it could not be read (then it installs, as before).
pub fn install_precheck(installed: Option<&str>, app: &str, from: bool) -> Result<(), String> {
    match installed.map(str::trim).filter(|v| !from && release::is_newer(v, app)) {
        Some(v) => Err(format!(
            "원격에 더 새 버전(v{})이 있어서 설치하지 않았어요. 앱을 업데이트해 주세요.",
            v.trim_start_matches('v')
        )),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 8.12: the seven rows of table 7.
    #[test]
    fn a_newer_remote_is_never_put_back() {
        let app = "0.3.1";
        assert_eq!(remote_action("0.3.0", app, false), RemoteAction::UpdateRemote, "lower");
        assert_eq!(remote_action("0.3.1", app, false), RemoteAction::None, "same");
        assert_eq!(remote_action(" 0.3.1 ", app, true), RemoteAction::UpdateRemote, "same, protocol differs");
        let newer = remote_action("0.3.2", app, false);
        assert_eq!(newer, RemoteAction::UpdateApp { remote: "0.3.2".into() }, "higher");
        assert_eq!(
            newer.note(app).unwrap(),
            "원격 백엔드(v0.3.2)가 이 앱(v0.3.1)보다 새 버전이에요. 앱을 업데이트해 주세요."
        );
        assert!(!newer.updates_remote());
        assert!(!remote_action("0.10.0", app, true).updates_remote(), "higher with another protocol");
        assert_eq!(remote_action("", app, false), RemoteAction::None, "unknown");
        assert_eq!(remote_action("", app, true), RemoteAction::UpdateRemote, "unknown, protocol differs");
        let odd = remote_action("0.4.0-rc1", app, false);
        assert_eq!(odd, RemoteAction::Incomparable { remote: "0.4.0-rc1".into() });
        assert_eq!(
            odd.note(app).unwrap(),
            "원격 v0.4.0-rc1 · 이 앱 v0.3.1. 버전을 비교할 수 없어서 원격을 바꾸지 않아요."
        );
        assert!(RemoteAction::UpdateRemote.note(app).is_none());
    }

    /// 8.12: `machine install`.
    #[test]
    fn install_refuses_only_a_newer_installed_version_without_from() {
        assert_eq!(
            install_precheck(Some("0.4.0"), "0.3.1", false).unwrap_err(),
            "원격에 더 새 버전(v0.4.0)이 있어서 설치하지 않았어요. 앱을 업데이트해 주세요."
        );
        install_precheck(Some("0.4.0"), "0.3.1", true).unwrap();
        install_precheck(None, "0.3.1", false).unwrap();
        install_precheck(Some(""), "0.3.1", false).unwrap();
        install_precheck(Some("0.3.1"), "0.3.1", false).unwrap();
        install_precheck(Some("0.3.0"), "0.3.1", false).unwrap();
        install_precheck(Some("garbage"), "0.3.1", false).unwrap();
    }
}
