//! Why an update stopped (docs/app-update-spec.md 5).

use std::fmt;

/// One row of the spec's table 5. `text()` is the short sentence for the card and the toast; the
/// details (curl's message, a path) go in [`UpdateError::details`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reason {
    /// The internet or GitHub could not be reached (curl could not resolve or connect).
    Connect,
    /// GitHub refused: HTTP 403 or 429 (rate limits), or a 5xx while checking.
    GitHubRefused,
    /// The download broke off or timed out, or another HTTP error while downloading.
    Interrupted,
    /// The file's size or SHA-256 differs from the release's.
    Mismatch,
    /// The zip could not be unpacked.
    Unpack,
    /// The zip's entries, the unpacked files, the version or the signature are not what a release
    /// holds.
    Content,
    /// The disk is full.
    DiskFull,
    /// Renaming the app failed; holds the OS error.
    Swap(String),
    /// macOS refused to replace the bundle (`EPERM`, `EACCES`: App Management, 4.3 "막힐 때"). The
    /// card asks to allow it or to replace the app in Finder instead of showing a failure.
    MacBlocked,
    /// The new app did not show it started, and the old one was put back.
    NotStarted,
    /// Another Wovi window holds the update lock.
    Busy,
    /// The release's description is not what we expect (no `x.y.z` tag, a file address elsewhere,
    /// not newer than this app, no file for this PC).
    BadRelease,
    /// The user cancelled. Not a failure: the card goes back to "새 버전 있음" and shows nothing.
    Cancelled,
}

impl Reason {
    /// The sentence from table 5, without the "업데이트하지 못했어요: " the screen puts first.
    pub fn text(&self) -> String {
        match self {
            Reason::Connect => "GitHub에 연결하지 못했어요".into(),
            Reason::GitHubRefused => "GitHub가 지금 답하지 않아요. 잠시 뒤 다시 해 주세요".into(),
            Reason::Interrupted => "받다가 끊겼어요".into(),
            Reason::Mismatch => "받은 파일이 릴리스와 달라요".into(),
            Reason::Unpack => "받은 파일을 풀지 못했어요".into(),
            Reason::Content => "받은 파일의 내용이 예상과 달라요".into(),
            Reason::DiskFull => "저장 공간이 부족해요".into(),
            Reason::Swap(os) => format!("앱을 바꾸지 못했어요: {os}"),
            Reason::MacBlocked => "macOS가 앱 교체를 막았어요".into(),
            Reason::NotStarted => "새 버전이 켜지지 않아 이전 버전으로 돌아왔어요".into(),
            Reason::Busy => "다른 Wovi 창이 업데이트하는 중이에요".into(),
            Reason::BadRelease => "릴리스 정보가 예상과 달라요".into(),
            Reason::Cancelled => "취소했어요".into(),
        }
    }
}

/// A failed step: the reason for the card, the details for the toast's 자세히.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdateError {
    pub reason: Reason,
    pub details: String,
}

impl UpdateError {
    pub fn new(reason: Reason, details: impl Into<String>) -> Self {
        Self { reason, details: details.into() }
    }

    /// The card's sentence (table 5).
    pub fn text(&self) -> String {
        self.reason.text()
    }

    pub fn is_cancelled(&self) -> bool {
        self.reason == Reason::Cancelled
    }

    pub(crate) fn cancelled() -> Self {
        Self::new(Reason::Cancelled, "")
    }

    /// An I/O error while writing: a full disk is said as such, anything else as `fallback`.
    pub(crate) fn io(fallback: Reason, what: &str, error: &std::io::Error) -> Self {
        let reason = if is_disk_full(error) { Reason::DiskFull } else { fallback };
        Self::new(reason, format!("{what}: {error}"))
    }
}

impl fmt::Display for UpdateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.details.is_empty() {
            f.write_str(&self.text())
        } else {
            write!(f, "{} ({})", self.text(), self.details)
        }
    }
}

impl std::error::Error for UpdateError {}

fn is_disk_full(error: &std::io::Error) -> bool {
    // ENOSPC on Unix, ERROR_DISK_FULL and ERROR_HANDLE_DISK_FULL on Windows.
    error.kind() == std::io::ErrorKind::StorageFull
        || matches!(error.raw_os_error(), Some(code) if (cfg!(unix) && code == 28) || (cfg!(windows) && (code == 112 || code == 39)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_reason_says_the_sentence_of_table_5() {
        let rows = [
            (Reason::Connect, "GitHub에 연결하지 못했어요"),
            (Reason::GitHubRefused, "GitHub가 지금 답하지 않아요. 잠시 뒤 다시 해 주세요"),
            (Reason::Interrupted, "받다가 끊겼어요"),
            (Reason::Mismatch, "받은 파일이 릴리스와 달라요"),
            (Reason::Unpack, "받은 파일을 풀지 못했어요"),
            (Reason::Content, "받은 파일의 내용이 예상과 달라요"),
            (Reason::DiskFull, "저장 공간이 부족해요"),
            (
                Reason::Swap("Access is denied. (os error 5)".into()),
                "앱을 바꾸지 못했어요: Access is denied. (os error 5)",
            ),
            (Reason::MacBlocked, "macOS가 앱 교체를 막았어요"),
            (Reason::NotStarted, "새 버전이 켜지지 않아 이전 버전으로 돌아왔어요"),
            (Reason::Busy, "다른 Wovi 창이 업데이트하는 중이에요"),
            (Reason::BadRelease, "릴리스 정보가 예상과 달라요"),
        ];
        for (reason, text) in rows {
            assert_eq!(reason.text(), text);
        }
        let e = UpdateError::new(Reason::Connect, "curl: (6) Could not resolve host");
        assert_eq!(e.text(), "GitHub에 연결하지 못했어요");
        assert!(e.to_string().contains("Could not resolve host"));
        let full = std::io::Error::from(std::io::ErrorKind::StorageFull);
        assert_eq!(UpdateError::io(Reason::Unpack, "x", &full).reason, Reason::DiskFull);
        let other = std::io::Error::from(std::io::ErrorKind::PermissionDenied);
        assert_eq!(UpdateError::io(Reason::Unpack, "x", &other).reason, Reason::Unpack);
    }
}
