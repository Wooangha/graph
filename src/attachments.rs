//! Storage and message formatting for local chat image attachments.

use std::collections::HashSet;
use std::fs;
use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, bail};

/// Whether the file name has one of the image extensions supported by chat.
pub fn is_image_path(path: &Path) -> bool {
    path.extension().and_then(|ext| ext.to_str()).is_some_and(|ext| {
        ["png", "jpg", "jpeg", "webp", "gif", "bmp"].iter().any(|supported| ext.eq_ignore_ascii_case(supported))
    })
}

/// Identifies network or device destinations without accessing the filesystem, on every OS.
/// Percent escapes are decoded once; double-encoded escapes are not decoded a second time.
/// Malformed escapes remain literal so local filenames containing '%' stay usable.
pub fn is_network_or_device_path(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut cursor = 0;
    while cursor < bytes.len() {
        if bytes[cursor] == b'%'
            && let Some(high) = bytes.get(cursor + 1).and_then(|byte| char::from(*byte).to_digit(16))
            && let Some(low) = bytes.get(cursor + 2).and_then(|byte| char::from(*byte).to_digit(16))
        {
            decoded.push((high * 16 + low) as u8);
            cursor += 3;
        } else {
            decoded.push(bytes[cursor]);
            cursor += 1;
        }
    }
    let decoded = String::from_utf8_lossy(&decoded);
    if decoded.chars().any(char::is_control) {
        return true;
    }
    let normalized = decoded.replace('\\', "/");
    let path = if normalized.get(..5).is_some_and(|prefix| prefix.eq_ignore_ascii_case("file:")) {
        let remainder = &normalized[5..];
        if let Some(remainder) = remainder.strip_prefix("//") {
            let boundary = remainder.find('/').unwrap_or(remainder.len());
            let authority = &remainder[..boundary];
            if !authority.is_empty() && !authority.eq_ignore_ascii_case("localhost") {
                return true;
            }
            &remainder[boundary..]
        } else {
            remainder
        }
    } else {
        &normalized
    };
    path.starts_with("//") || path.starts_with("/??/")
}

/// The attachments folder of this process's store: the store folder's sibling
/// `<store folder>-attachments` (attachments spec 3.2). Outside the store, so the agents' store
/// guards do not stop them reading it. It may not exist yet.
pub fn attachments_dir() -> PathBuf {
    #[cfg(test)]
    {
        attachments_dir_for(&crate::store::test_store_root())
    }
    #[cfg(not(test))]
    {
        attachments_dir_for(crate::store::Store::open_default().root())
    }
}

/// `<store>-attachments` next to `store`.
pub fn attachments_dir_for(store: &Path) -> PathBuf {
    let store = std::path::absolute(store).unwrap_or_else(|_| store.to_path_buf());
    // `a/b/` and `a/b/.` name `b`; components drop both.
    let store: PathBuf = store.components().collect();
    match (store.parent(), store.file_name()) {
        (Some(parent), Some(name)) => {
            let mut sibling = name.to_os_string();
            sibling.push("-attachments");
            parent.join(sibling)
        }
        _ => fallback_dir(),
    }
}

/// Where attachments go when the sibling folder can't be made; also the old place on every OS
/// but Windows.
pub fn fallback_dir() -> PathBuf {
    std::env::temp_dir().join("ai-graph-attachments")
}

/// Where Windows kept pasted pictures before (inside the store, `%APPDATA%\\ai-graph\\attachments`).
/// Still read, never moved or emptied.
pub fn legacy_windows_dir() -> Option<PathBuf> {
    std::env::var_os("APPDATA")
        .filter(|v| !v.is_empty())
        .map(|root| PathBuf::from(root).join("ai-graph").join("attachments"))
}

/// Folders whose files count as attachments: the sibling folder and the fallback one.
pub fn attachment_roots() -> Vec<PathBuf> {
    vec![attachments_dir(), fallback_dir()]
}

/// Only the badge changes: the Markdown link and the stored path stay intact.
#[cfg(feature = "gui")]
pub fn attachment_badge_name(display: &str, url: &str) -> String {
    if let Some(path) = local_path(url) {
        let badge = attachment_badge_name_in(display, &path, &attachment_roots());
        if badge != display {
            return badge.to_owned();
        }
    }
    // A remote backend's copy is not in this PC's folders: known by its place alone.
    remote_copy_name(url).map_or(display, |name| copy_badge(display, &name)).to_owned()
}

#[cfg(any(feature = "gui", test))]
fn attachment_badge_name_in<'a>(display: &'a str, path: &Path, roots: &[PathBuf]) -> &'a str {
    if path.components().any(|c| c == std::path::Component::ParentDir)
        || !roots.iter().any(|root| path.starts_with(root) && path != root)
    {
        return display;
    }
    match path.file_name().and_then(|n| n.to_str()) {
        Some(name) => copy_badge(display, name),
        None => display,
    }
}

/// The file name of a `file://` address shaped like a copy in some PC's attachments folder:
/// `…/<folder>-attachments/YYYY-MM/<ms>-<n>-<name>`, with any slashes (a remote backend may be
/// another OS). Anything else is not one, and keeps its name whole.
#[cfg(any(feature = "gui", test))]
fn remote_copy_name(url: &str) -> Option<String> {
    let rest = url.get(..7).filter(|p| p.eq_ignore_ascii_case("file://")).map(|_| &url[7..])?;
    let path = percent_decode(rest.split(['?', '#']).next()?)?;
    let parts: Vec<&str> = path.split(['/', '\\']).collect();
    if parts.contains(&"..") {
        return None;
    }
    let [.., root, month, name] = parts.as_slice() else {
        return None;
    };
    let month_ok = month.len() == 7
        && month.bytes().enumerate().all(|(i, b)| if i == 4 { b == b'-' } else { b.is_ascii_digit() })
        && (1..=12).contains(&month[5..].parse::<u8>().ok()?);
    let root_ok = root.len() > "-attachments".len() && root.ends_with("-attachments");
    (month_ok && root_ok && !name.is_empty()).then(|| name.to_string())
}

/// `display` without the copy's `{ms}-{n}-` when it names the copy `name`.
#[cfg(any(feature = "gui", test))]
fn copy_badge<'a>(display: &'a str, name: &str) -> &'a str {
    // A descriptive or already-original link label wins over the copied basename.
    let matches_name = |text: &str| text == name || text.strip_prefix(name).is_some_and(|s| s.starts_with(':'));
    if !matches_name(display) && !percent_decode(display).is_some_and(|text| matches_name(&text)) {
        return display;
    }
    let Some((ms, rest)) = display.split_once('-') else {
        return display;
    };
    let Some((serial, name)) = rest.split_once('-') else {
        return display;
    };
    if ms.len() == 13
        && ms.bytes().all(|b| b.is_ascii_digit())
        && !serial.is_empty()
        && serial.bytes().all(|b| b.is_ascii_digit())
        && !name.is_empty()
    {
        name
    } else {
        display
    }
}

/// This month's folder for new attachments, made if needed. The sibling folder, else the
/// fallback one (with one warning in the backend's log).
pub fn month_dir() -> anyhow::Result<PathBuf> {
    month_dir_in(&attachments_dir(), &fallback_dir())
}

/// Said once to the user of this process when attachments first went to the fallback folder.
static FALLBACK_NOTICE: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// The notice that attachments went to the temp folder, the first time this is asked after it
/// happened (once per process).
#[cfg_attr(not(feature = "gui"), allow(dead_code))]
pub fn take_fallback_notice() -> Option<String> {
    FALLBACK_NOTICE.lock().unwrap_or_else(|e| e.into_inner()).take()
}

fn month_dir_in(primary: &Path, fallback: &Path) -> anyhow::Result<PathBuf> {
    let month = this_month();
    Ok(usable_root(primary, fallback, &month)?.join(month))
}

fn this_month() -> String {
    chrono::Local::now().format("%Y-%m").to_string()
}

/// `primary`, or else `fallback`: the one where the folder `sub` is there or could be made.
fn usable_root<'a>(primary: &'a Path, fallback: &'a Path, sub: &str) -> anyhow::Result<&'a Path> {
    static WARNED: std::sync::Once = std::sync::Once::new();
    let made = |root: &'a Path| private_dir(root).and_then(|()| private_dir(&root.join(sub))).map(|()| root);
    match made(primary) {
        Ok(root) => Ok(root),
        Err(error) => {
            WARNED.call_once(|| {
                eprintln!("[attachments] {}을(를) 쓰지 못해 {}에 둬요: {error}", primary.display(), fallback.display());
                *FALLBACK_NOTICE.lock().unwrap_or_else(|e| e.into_inner()) = Some(format!(
                    "첨부 폴더 {}을(를) 쓰지 못해 임시 폴더 {}에 뒀어요. 컴퓨터를 다시 켜면 지워질 수 있어요.",
                    primary.display(),
                    fallback.display()
                ));
            });
            made(fallback).with_context(|| format!("failed to use the attachment directory {}", fallback.display()))
        }
    }
}

/// Makes `dir` (and missing parents) readable by this user only, or checks the one there: it
/// must be a real folder, not a link, and on Unix this user's; a looser mode is narrowed to
/// `0700`. Copies may hold secrets, and the fallback lives in the shared temp folder.
fn private_dir(dir: &Path) -> std::io::Result<()> {
    match dir.symlink_metadata() {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(std::io::Error::other(format!("{} is a link", dir.display())));
            }
            if !meta.is_dir() {
                return Err(std::io::Error::other(format!("{} is not a folder", dir.display())));
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::{MetadataExt, PermissionsExt};
                // SAFETY: `geteuid` has no preconditions and cannot fail.
                if meta.uid() != unsafe { libc::geteuid() } {
                    return Err(std::io::Error::other(format!("{} belongs to another user", dir.display())));
                }
                if meta.mode() & 0o077 != 0 {
                    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
                }
            }
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let mut builder = fs::DirBuilder::new();
            builder.recursive(true);
            #[cfg(unix)]
            std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
            builder.create(dir)?;
            // Made by someone else in between (a shared temp folder): check it as above.
            private_dir_made(dir)
        }
        Err(e) => Err(e),
    }
}

fn private_dir_made(dir: &Path) -> std::io::Result<()> {
    match dir.symlink_metadata() {
        Ok(m) if m.is_dir() => private_dir(dir),
        Ok(_) => Err(std::io::Error::other(format!("{} is not a folder", dir.display()))),
        Err(e) => Err(e),
    }
}

/// A new file readable by this user only (`0600` on Unix); fails if the name is taken.
fn create_private(path: &Path) -> std::io::Result<fs::File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)
}

/// The largest file one may attach (20 MiB).
pub const MAX_FILE_BYTES: u64 = 20 * 1024 * 1024;
/// How many attachments one message may have.
pub const MAX_FILES: usize = 10;
/// All attachments of one message together (50 MiB).
pub const MAX_TOTAL_BYTES: u64 = 50 * 1024 * 1024;

/// Characters a name loses: the drawings' hidden ones (direction marks and isolates, line and
/// paragraph separators, zero-width space, BOM), and more that show as nothing (soft hyphen,
/// Mongolian vowel separator, zero-width non-joiner, invisible operators, tag characters).
/// Control characters are not here: they become `_`.
fn hidden_in_name(c: char) -> bool {
    !c.is_control()
        && (crate::drawing::chart::is_hidden(c)
            || matches!(c, '\u{00AD}' | '\u{180E}' | '\u{200C}' | '\u{2061}'..='\u{2064}' | '\u{E0000}'..='\u{E007F}'))
}

/// The longest kept name: 80 characters, and with the `{ms}-{n}-` before it (40 bytes at most)
/// within the 255 bytes file systems allow.
const NAME_CHARS: usize = 80;
const NAME_BYTES: usize = 255 - 40;

/// A file name made safe to keep (attachments spec 3.3): no hidden characters, separators,
/// colons or control characters (and none Windows can't store), no spaces or dots at either end,
/// at most 80 characters and 215 bytes with the extension kept. Empty becomes `file`.
pub fn sanitize_name(raw: &str) -> String {
    let cleaned: String =
        raw.chars()
            .filter(|c| !hidden_in_name(*c))
            .map(|c| {
                if c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
                    '_'
                } else {
                    c
                }
            })
            .collect();
    let trimmed = cleaned.trim_matches(|c: char| c.is_whitespace() || c == '.');
    if trimmed.is_empty() {
        return "file".into();
    }
    if trimmed.chars().count() <= NAME_CHARS && trimmed.len() <= NAME_BYTES {
        return trimmed.to_string();
    }
    let ext = Path::new(trimmed).extension().and_then(|e| e.to_str()).filter(|e| e.chars().count() < 20);
    let (stem, tail) = match ext {
        Some(ext) => (&trimmed[..trimmed.len() - ext.len() - 1], format!(".{ext}")),
        None => (trimmed, String::new()),
    };
    let mut kept = String::new();
    for c in stem.chars() {
        if kept.chars().count() + 1 + tail.chars().count() > NAME_CHARS
            || kept.len() + c.len_utf8() + tail.len() > NAME_BYTES
        {
            break;
        }
        kept.push(c);
    }
    let kept = kept.trim_end_matches(|c: char| c.is_whitespace() || c == '.');
    if kept.is_empty() { format!("file{tail}") } else { format!("{kept}{tail}") }
}

/// The kind the agent is told (attachments spec 3.6): by extension, else `text` when the first
/// 8 KB are UTF-8 (without NUL), else `binary`.
pub fn kind_label(path: &Path) -> &'static str {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or_default().to_ascii_lowercase();
    match ext.as_str() {
        "pdf" => "PDF",
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "svg" | "tif" | "tiff" | "heic" | "ico" => "image",
        "zip" | "tar" | "gz" | "tgz" | "7z" | "rar" => "archive",
        "docx" | "xlsx" | "pptx" | "hwp" | "hwpx" => "office document",
        _ => {
            let mut head = Vec::with_capacity(8192);
            let read = fs::File::open(path).and_then(|f| f.take(8192).read_to_end(&mut head));
            if read.is_ok() && looks_like_text(&head) { "text" } else { "binary" }
        }
    }
}

fn looks_like_text(head: &[u8]) -> bool {
    if head.contains(&0) {
        return false;
    }
    match std::str::from_utf8(head) {
        Ok(_) => true,
        // Only a character cut at the 8 KB end.
        Err(e) => e.error_len().is_none(),
    }
}

/// `512 B`, `14.0 KB`, `1.2 MB` (1024-based, one decimal).
pub fn format_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    if bytes < 1024 {
        format!("{bytes} B")
    } else if (bytes as f64) < KB * KB {
        format!("{:.1} KB", bytes as f64 / KB)
    } else {
        format!("{:.1} MB", bytes as f64 / (KB * KB))
    }
}

/// Names that may hold secrets (attachments spec 2): the chip warns, nothing is stopped.
#[cfg_attr(not(feature = "gui"), allow(dead_code))]
pub fn looks_secret(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    let ext = |e: &str| n.ends_with(e) && n.len() > e.len();
    n == ".env"
        || n.starts_with(".env.")
        || n == "id_rsa"
        || n == "id_ed25519"
        || [".pem", ".key", ".p12", ".pfx", ".kdbx"].iter().any(|e| ext(e))
        || (n.starts_with("credentials") && n.ends_with(".json"))
}

/// Why a file was not taken (attachments spec 2).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[cfg_attr(not(feature = "gui"), allow(dead_code))]
pub enum Refusal {
    Folder,
    NotAllowed,
    Unreadable,
    TooBig,
    TooMany,
    TotalTooBig,
}

#[cfg_attr(not(feature = "gui"), allow(dead_code))]
impl Refusal {
    fn short(self) -> &'static str {
        match self {
            Refusal::Folder => "폴더",
            Refusal::NotAllowed => "첨부할 수 없는 파일",
            Refusal::Unreadable => "읽지 못함",
            Refusal::TooBig => "20MB 초과",
            Refusal::TooMany => "10개 초과",
            Refusal::TotalTooBig => "합계 50MB 초과",
        }
    }
}

/// What a path is, as `admit` needs it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(feature = "gui"), allow(dead_code))]
pub enum Probe {
    File(u64),
    Folder,
    /// A device, socket, pipe, or anything else that is not a plain file.
    Other,
    Missing,
}

/// `path` with links followed.
#[cfg_attr(not(feature = "gui"), allow(dead_code))]
pub fn probe(path: &Path) -> Probe {
    match fs::metadata(path) {
        Ok(m) if m.is_file() => Probe::File(m.len()),
        Ok(m) if m.is_dir() => Probe::Folder,
        Ok(_) => Probe::Other,
        Err(_) => Probe::Missing,
    }
}

/// The outcome of adding picked paths to a message's attachments.
#[derive(Debug, Default, PartialEq)]
#[cfg_attr(not(feature = "gui"), allow(dead_code))]
pub struct Admitted {
    /// Pictures (shown and passed as images).
    pub images: Vec<PathBuf>,
    /// Other files, with the size seen now.
    pub files: Vec<(PathBuf, u64)>,
    /// The refused, with the reason.
    pub refused: Vec<(PathBuf, Refusal)>,
}

#[cfg_attr(not(feature = "gui"), allow(dead_code))]
impl Admitted {
    /// One notice for everything refused (attachments spec 2), or none.
    pub fn notice(&self) -> Option<String> {
        let name = |p: &Path| p.file_name().unwrap_or(p.as_os_str()).to_string_lossy().into_owned();
        match self.refused.as_slice() {
            [] => None,
            [(path, why)] => Some(match why {
                Refusal::Folder => "폴더는 첨부할 수 없어요. 안의 파일을 골라 주세요".into(),
                Refusal::NotAllowed => "이 파일은 첨부할 수 없어요".into(),
                Refusal::Unreadable => format!("{}을(를) 읽지 못했어요", name(path)),
                Refusal::TooBig => format!("{}은(는) 20MB보다 커서 첨부할 수 없어요", name(path)),
                Refusal::TooMany => "한 번에 10개까지 첨부할 수 있어요".into(),
                Refusal::TotalTooBig => "첨부한 파일이 모두 50MB를 넘어요".into(),
            }),
            many => {
                let mut counts: Vec<(Refusal, usize)> = Vec::new();
                for (_, why) in many {
                    match counts.iter_mut().find(|(r, _)| r == why) {
                        Some((_, n)) => *n += 1,
                        None => counts.push((*why, 1)),
                    }
                }
                counts.sort();
                let parts: Vec<String> = counts.iter().map(|(r, n)| format!("{} {n}", r.short())).collect();
                Some(format!("파일 {}개를 첨부하지 못했어요: {}", many.len(), parts.join(", ")))
            }
        }
    }
}

/// Adds `picked` to a message that already has `have` (paths and sizes, pictures and files):
/// folders, devices, network paths, files over 20 MB, the 11th, and what would pass 50 MB in all
/// are refused; a path already there is skipped; empty files are taken.
#[cfg_attr(not(feature = "gui"), allow(dead_code))]
pub fn admit(have: &[(PathBuf, u64)], picked: Vec<PathBuf>, probe: impl Fn(&Path) -> Probe) -> Admitted {
    let key = |p: &Path| {
        let canonical = fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
        if cfg!(windows) { PathBuf::from(canonical.to_string_lossy().to_lowercase()) } else { canonical }
    };
    let mut seen: HashSet<PathBuf> = have.iter().map(|(p, _)| key(p)).collect();
    let mut count = have.len();
    let mut total: u64 = have.iter().map(|(_, n)| n).sum();
    let mut out = Admitted::default();
    for path in picked {
        if is_network_or_device_path(&path.to_string_lossy()) {
            out.refused.push((path, Refusal::NotAllowed));
            continue;
        }
        let size = match probe(&path) {
            Probe::File(n) => n,
            Probe::Folder => {
                out.refused.push((path, Refusal::Folder));
                continue;
            }
            Probe::Other => {
                out.refused.push((path, Refusal::NotAllowed));
                continue;
            }
            Probe::Missing => {
                out.refused.push((path, Refusal::Unreadable));
                continue;
            }
        };
        if !seen.insert(key(&path)) {
            continue;
        }
        let why = if size > MAX_FILE_BYTES {
            Some(Refusal::TooBig)
        } else if count >= MAX_FILES {
            Some(Refusal::TooMany)
        } else if total + size > MAX_TOTAL_BYTES {
            Some(Refusal::TotalTooBig)
        } else {
            None
        };
        if let Some(why) = why {
            out.refused.push((path, why));
            continue;
        }
        count += 1;
        total += size;
        if is_image_path(&path) {
            out.images.push(path);
        } else {
            out.files.push((path, size));
        }
    }
    out
}

/// A copy that could not be made: which file and why (in Korean, for the notice).
#[derive(Debug)]
#[cfg_attr(not(feature = "gui"), allow(dead_code))]
pub struct CopyFailure {
    pub index: usize,
    pub reason: String,
}

/// Copies `sources` into `dir` as `{ms}-{n}-{name}` (attachments spec 3.1, 3.3). All or nothing:
/// on a failure the copies already made are removed.
#[cfg_attr(not(feature = "gui"), allow(dead_code))]
pub fn copy_all_into(dir: &Path, sources: &[PathBuf]) -> Result<Vec<PathBuf>, CopyFailure> {
    let ms = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or_default();
    let mut made: Vec<PathBuf> = Vec::new();
    for (index, source) in sources.iter().enumerate() {
        let name = sanitize_name(&source.file_name().unwrap_or_default().to_string_lossy());
        match copy_one(dir, source, ms, index, &name) {
            Ok(path) => made.push(path),
            Err(reason) => {
                for path in &made {
                    let _ = fs::remove_file(path);
                }
                return Err(CopyFailure { index, reason });
            }
        }
    }
    Ok(made)
}

#[cfg_attr(not(feature = "gui"), allow(dead_code))]
fn copy_one(dir: &Path, source: &Path, ms: u128, index: usize, name: &str) -> Result<PathBuf, String> {
    let reason = |e: std::io::Error| match e.kind() {
        std::io::ErrorKind::NotFound => "파일이 없어요(지워졌거나 옮겨졌어요)".to_string(),
        std::io::ErrorKind::PermissionDenied => "권한이 없어요".to_string(),
        std::io::ErrorKind::StorageFull => "디스크가 가득 찼어요".to_string(),
        _ => e.to_string(),
    };
    let file = fs::File::open(source).map_err(reason)?;
    let meta = file.metadata().map_err(reason)?;
    if !meta.is_file() {
        return Err("파일이 아니에요".into());
    }
    if meta.len() > MAX_FILE_BYTES {
        return Err("20MB를 넘어요".into());
    }
    let (path, mut out) = (0..1000)
        .find_map(|bump| {
            let path = dir.join(format!("{}-{index}-{name}", ms + bump));
            match create_private(&path) {
                Ok(out) => Some(Ok((path, out))),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => None,
                Err(e) => Some(Err(e)),
            }
        })
        .unwrap_or_else(|| Err(std::io::Error::other("이름이 모두 쓰였어요")))
        .map_err(reason)?;
    let copied = std::io::copy(&mut file.take(MAX_FILE_BYTES + 1), &mut out);
    let result = match copied {
        Ok(n) if n > MAX_FILE_BYTES => Err("20MB를 넘어요".to_string()),
        Ok(_) => out.sync_all().map_err(reason),
        Err(e) => Err(reason(e)),
    };
    drop(out);
    match result {
        Ok(()) => Ok(path),
        Err(e) => {
            let _ = fs::remove_file(&path);
            Err(e)
        }
    }
}

/// Copies `sources` into this month's attachments folder (see `copy_all_into`).
#[cfg_attr(not(feature = "gui"), allow(dead_code))]
pub fn copy_for_send(sources: &[PathBuf]) -> Result<Vec<PathBuf>, CopyFailure> {
    if sources.is_empty() {
        return Ok(Vec::new());
    }
    let dir = month_dir().map_err(|e| CopyFailure { index: 0, reason: format!("{e:#}") })?;
    copy_all_into(&dir, sources)
}

/// Keeps bytes another PC uploaded (`POST /api/attachments/file`) under the name rules.
pub fn save_named_bytes(name: &str, bytes: &[u8]) -> anyhow::Result<PathBuf> {
    if bytes.len() as u64 > MAX_FILE_BYTES {
        bail!("file exceeds 20 MB");
    }
    let dir = month_dir()?;
    save_named_bytes_in(&dir, name, bytes)
}

fn save_named_bytes_in(dir: &Path, name: &str, bytes: &[u8]) -> anyhow::Result<PathBuf> {
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let name = sanitize_name(name);
    let ms = SystemTime::now().duration_since(UNIX_EPOCH).context("system clock is before the Unix epoch")?.as_millis();
    loop {
        let n = SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let path = dir.join(format!("{ms}-{n}-{name}"));
        let mut file = match create_private(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error).with_context(|| format!("failed to create {}", path.display())),
        };
        if let Err(error) = file.write_all(bytes) {
            drop(file);
            let _ = fs::remove_file(&path);
            return Err(error).with_context(|| format!("failed to save {}", path.display()));
        }
        return Ok(path);
    }
}

// ───── what a phone sends (mobile spec 4.8) ─────

/// In an attachments folder: what phones have uploaded and not sent in a message yet.
const UPLOADS: &str = "uploads";

/// A new empty file for the upload `id`, a name made here: the attachments folder it is in (`own`,
/// or else `shared`) and the file.
pub fn new_upload(own: &Path, shared: &Path, id: &str) -> anyhow::Result<(PathBuf, PathBuf)> {
    let root = usable_root(own, shared, UPLOADS)?;
    let path = root.join(UPLOADS).join(id);
    create_private(&path)?;
    Ok((root.to_path_buf(), path))
}

/// Moves an upload of `size` bytes to this month's folder in the same `root`, as `{ms}-{n}-{name}`
/// and with the time of now: `첨부 폴더 비우기` keeps what is new. `NotFound`: the file, or a part
/// of it, isn't there any more.
pub fn send_upload(root: &Path, from: &Path, name: &str, size: u64) -> std::io::Result<PathBuf> {
    let ms = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or_default();
    send_upload_at(root, from, name, size, ms)
}

fn send_upload_at(root: &Path, from: &Path, name: &str, size: u64, ms: u128) -> std::io::Result<PathBuf> {
    let file = OpenOptions::new().write(true).open(from)?;
    match file.metadata()?.len().cmp(&size) {
        std::cmp::Ordering::Less => return Err(std::io::ErrorKind::NotFound.into()),
        std::cmp::Ordering::Equal => {}
        // Left by a write that failed and couldn't be undone.
        std::cmp::Ordering::Greater => file.set_len(size)?,
    }
    // Before the move: there is no moment when it lies there and looks old.
    file.set_modified(SystemTime::now())?;
    file.sync_all()?;
    drop(file);
    let other = |e: std::io::Error| std::io::Error::other(e.to_string());
    let month = root.join(this_month());
    private_dir(root).and_then(|()| private_dir(&month)).map_err(other)?;
    move_into(&month, from, ms, name)
}

/// The name is taken first, and the move goes over the empty file: on Unix a move replaces whatever
/// is there without a word, and the app puts its copies in the same folder.
fn move_into(dir: &Path, from: &Path, ms: u128, name: &str) -> std::io::Result<PathBuf> {
    for n in 0..1000 {
        let path = dir.join(format!("{ms}-{n}-{name}"));
        match create_private(&path) {
            Ok(file) => drop(file),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(std::io::Error::other(e.to_string())),
        }
        return match fs::rename(from, &path) {
            Ok(()) => Ok(path),
            Err(e) => {
                let _ = fs::remove_file(&path);
                Err(e)
            }
        };
    }
    Err(std::io::Error::other("every name is taken"))
}

/// Puts an upload back that didn't go out with its message.
pub fn unsend_upload(sent: &Path, back: &Path) -> std::io::Result<()> {
    if let Some(dir) = back.parent() {
        private_dir(dir)?;
    }
    fs::rename(sent, back)
}

/// Removes the uploads in the attachments folder `root`: those not written to for `age`, or all.
/// Nothing if `root` or the folder in it is a link, or another user's.
pub fn clear_uploads(root: &Path, age: Option<std::time::Duration>) {
    let dir = root.join(UPLOADS);
    if !is_own_dir(root) || !is_own_dir(&dir) {
        return;
    }
    for entry in fs::read_dir(&dir).into_iter().flatten().flatten() {
        let Ok(meta) = entry.path().symlink_metadata() else { continue };
        let old = age.is_none_or(|age| {
            meta.modified().is_ok_and(|t| SystemTime::now().duration_since(t).is_ok_and(|since| since >= age))
        });
        // Only files are ever made there. A link goes itself, not what it points at.
        if old && !meta.is_dir() {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// A real folder of this user's. Nothing is made or changed.
fn is_own_dir(dir: &Path) -> bool {
    let Ok(meta) = dir.symlink_metadata() else { return false };
    #[cfg(unix)]
    // SAFETY: `geteuid` has no preconditions and cannot fail.
    let own = std::os::unix::fs::MetadataExt::uid(&meta) == unsafe { libc::geteuid() };
    #[cfg(not(unix))]
    let own = true;
    meta.is_dir() && own
}

/// The folders the app made in `dir`: real (not linked) folders named `YYYY-MM`.
fn month_folders(dir: &Path) -> Vec<PathBuf> {
    let is_month = |name: &str| {
        let b = name.as_bytes();
        b.len() == 7 && b[4] == b'-' && b.iter().enumerate().all(|(i, c)| i == 4 || c.is_ascii_digit())
    };
    match dir.symlink_metadata() {
        Ok(m) if m.is_dir() => {}
        _ => return Vec::new(),
    }
    let Ok(entries) = fs::read_dir(dir) else { return Vec::new() };
    entries
        .flatten()
        .filter(|e| e.file_name().to_str().is_some_and(is_month))
        .filter(|e| e.path().symlink_metadata().is_ok_and(|m| m.is_dir()))
        .map(|e| e.path())
        .collect()
}

/// The folder `첨부 폴더 비우기` counts and empties: this PC's attachments folder, unless it is
/// the shared fallback one (a store at `/` or `..` has no sibling).
#[cfg_attr(not(feature = "gui"), allow(dead_code))]
pub fn emptiable_dir() -> Option<PathBuf> {
    emptiable(attachments_dir())
}

fn emptiable(dir: PathBuf) -> Option<PathBuf> {
    (dir != fallback_dir()).then_some(dir)
}

/// Bytes in the app's `YYYY-MM` folders in `dir`, links not followed (a link counts as itself,
/// not what it points at). A `dir` that is itself a link counts 0.
#[cfg_attr(not(feature = "gui"), allow(dead_code))]
pub fn folder_size(dir: &Path) -> u64 {
    fn walk(dir: &Path) -> u64 {
        let Ok(entries) = fs::read_dir(dir) else { return 0 };
        entries
            .flatten()
            .map(|e| match e.path().symlink_metadata() {
                Ok(m) if m.is_dir() => walk(&e.path()),
                Ok(m) if m.is_file() => m.len(),
                _ => 0,
            })
            .sum()
    }
    month_folders(dir).iter().map(|m| walk(m)).sum()
}

/// Removes what is in the app's `YYYY-MM` folders in `dir` (attachments spec 5a ①), but the
/// files in `keep` (pictures pasted into a message not sent yet). `dir` and anything else in it
/// stay. Links are removed themselves; what they point at stays. A `dir` that is itself a link
/// is left alone.
#[cfg_attr(not(feature = "gui"), allow(dead_code))]
pub fn empty_folder(dir: &Path, keep: &[PathBuf]) -> std::io::Result<()> {
    match dir.symlink_metadata() {
        Ok(m) if m.is_dir() => {}
        Ok(_) => return Err(std::io::Error::other("첨부 폴더가 폴더가 아니에요")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    }
    let same = |p: &Path| fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let keep: HashSet<PathBuf> = keep.iter().map(|p| same(p)).collect();
    // What was there when it began; a file made meanwhile (a message being sent, a paste) stays,
    // also one listed but written to after the start.
    let started = SystemTime::now() - std::time::Duration::from_secs(2);
    let mut listed = Vec::new();
    for month in month_folders(dir) {
        let entries: Vec<PathBuf> = fs::read_dir(&month)?.flatten().map(|e| e.path()).collect();
        listed.push((month, entries));
    }
    let mut first_error = None;
    for (month, entries) in listed {
        for path in entries {
            // Sending and pasting make plain files; only those can be new.
            let fresh = path.symlink_metadata().is_ok_and(|m| m.is_file() && m.modified().is_ok_and(|t| t >= started));
            if fresh || keep.contains(&same(&path)) {
                continue;
            }
            // `remove_dir_all` does not follow links inside (std's symlink-race fix).
            let removed = match path.symlink_metadata() {
                Ok(m) if m.is_dir() => fs::remove_dir_all(&path),
                Ok(_) => fs::remove_file(&path).or_else(|e| {
                    // A Windows directory link is removed as a directory.
                    if path.is_dir() { fs::remove_dir(&path) } else { Err(e) }
                }),
                Err(e) => Err(e),
            };
            if let Err(e) = removed {
                first_error.get_or_insert(e);
            }
        }
        // Empty now unless something was kept.
        let _ = fs::remove_dir(&month);
    }
    first_error.map_or(Ok(()), Err)
}

/// Save image bytes under a fresh name without replacing any existing file.
pub fn save_bytes_in(dir: &Path, ext: &str, bytes: &[u8]) -> anyhow::Result<PathBuf> {
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);

    let ext = ext.strip_prefix('.').unwrap_or(ext).to_ascii_lowercase();
    if !["png", "jpg", "jpeg", "webp", "gif", "bmp"].contains(&ext.as_str()) {
        bail!("unsupported image extension: {ext}");
    }
    private_dir(dir).with_context(|| format!("failed to create image attachment directory {}", dir.display()))?;
    let timestamp =
        SystemTime::now().duration_since(UNIX_EPOCH).context("system clock is before the Unix epoch")?.as_millis();
    loop {
        let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let path = dir.join(format!("paste-{timestamp}-{sequence}.{ext}"));
        let mut file = match create_private(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => {
                return Err(error).with_context(|| format!("failed to create image attachment {}", path.display()));
            }
        };
        if let Err(error) = file.write_all(bytes) {
            drop(file);
            let _ = fs::remove_file(&path);
            return Err(error).with_context(|| format!("failed to save image attachment {}", path.display()));
        }
        return Ok(path);
    }
}

/// Store an image copied or pasted into chat (also used by the remote daemon's `/api/attachments`).
pub fn save_clipboard_image(ext: &str, bytes: &[u8]) -> anyhow::Result<PathBuf> {
    save_bytes_in(&month_dir()?, ext, bytes)
}

/// Append Markdown images using escaped labels and percent-encoded file URLs.
#[cfg(test)]
pub fn compose_message_with_images(text: &str, images: &[PathBuf]) -> String {
    compose_message(text, images, &[])
}

/// Appends pictures as `![name](<file URL>)` and then files as `[name](<file URL>)`
/// (attachments spec 3.4).
pub fn compose_message(text: &str, images: &[PathBuf], files: &[PathBuf]) -> String {
    if images.is_empty() && files.is_empty() {
        return text.to_owned();
    }
    let mut message = text.trim_end().to_owned();
    if !message.is_empty() {
        message.push_str("\n\n");
    }
    let links = images.iter().map(|p| (true, p)).chain(files.iter().map(|p| (false, p)));
    for (index, (image, path)) in links.enumerate() {
        if index > 0 {
            message.push('\n');
        }
        let label = path.file_name().unwrap_or(path.as_os_str()).to_string_lossy();
        let label = label.replace('\\', "\\\\").replace('[', "\\[").replace(']', "\\]").replace(['\r', '\n'], " ");
        // A remote (POSIX) backend's path is absolute there even when this PC is Windows.
        let absolute = if path.is_absolute() || path.to_string_lossy().starts_with('/') {
            path.clone()
        } else {
            std::env::current_dir().map(|root| root.join(path)).unwrap_or_else(|_| path.clone())
        };
        let native = absolute.to_string_lossy();
        #[cfg(windows)]
        let native = if let Some(unc) = native.strip_prefix("\\\\?\\UNC\\") {
            format!("//{unc}").replace('\\', "/")
        } else {
            native.strip_prefix("\\\\?\\").unwrap_or(&native).replace('\\', "/")
        };
        let mut url = if native.starts_with('/') { "file://" } else { "file:///" }.to_owned();
        for byte in native.bytes() {
            if byte.is_ascii_alphanumeric() || b"-._~/:".contains(&byte) {
                url.push(char::from(byte));
            } else {
                use std::fmt::Write;
                let _ = write!(url, "%{byte:02X}");
            }
        }
        message.push_str(&format!("{}[{label}](<{url}>)", if image { "!" } else { "" }));
    }
    message
}

/// Files the user attached: `[…](file URL)` links (not pictures) to existing files inside an
/// attachments folder, in order, each once (attachments spec 3.5). Other links are the user's.
pub fn extract_attachment_paths(text: &str) -> Vec<PathBuf> {
    let roots: Vec<PathBuf> = attachment_roots().iter().filter_map(|r| fs::canonicalize(r).ok()).collect();
    extract_attachment_paths_in(text, &roots)
}

fn extract_attachment_paths_in(text: &str, roots: &[PathBuf]) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut seen = HashSet::new();
    for link in attachment_links(text).into_iter().filter(|l| !l.image) {
        let Some(path) = local_path(&text[link.target]) else { continue };
        let Ok(canonical) = fs::canonicalize(&path) else { continue };
        if !canonical.is_file() || !roots.iter().any(|root| canonical.starts_with(root) && canonical != *root) {
            continue;
        }
        if seen.insert(canonical) {
            files.push(path);
        }
    }
    files
}

/// An attachment link in a message, as the app writes them: `![name](<URL>)` for a picture,
/// `[name](<file:…>)` for a file. Byte ranges into the text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttachmentLink {
    /// The whole link, `!` included.
    pub span: std::ops::Range<usize>,
    pub image: bool,
    /// Between `<` and `>`.
    pub target: std::ops::Range<usize>,
}

/// The attachment links of `text`, in order, in one pass over it (and two over arrays of its
/// length): a `[` counts only with its matching `]` right before `(<`, and `>)` closing the
/// address, with no line break or `<` in between. `\` escapes the next character. Links do not nest; text inside a link is not looked
/// at again.
pub fn attachment_links(text: &str) -> Vec<AttachmentLink> {
    const NONE: usize = usize::MAX;
    let b = text.as_bytes();
    let n = b.len();
    // The matching `]` of each `[`.
    let mut close = vec![NONE; n];
    let mut open = Vec::new();
    let mut i = 0;
    while i < n {
        match b[i] {
            b'\\' => i += 1,
            b'[' => open.push(i),
            b']' => {
                if let Some(o) = open.pop() {
                    close[o] = i;
                }
            }
            _ => {}
        }
        i += 1;
    }
    // The first `>`, and the first line break or `<`, at or after each place.
    let mut next_gt = vec![NONE; n + 1];
    let mut next_bad = vec![NONE; n + 1];
    for i in (0..n).rev() {
        next_gt[i] = if b[i] == b'>' { i } else { next_gt[i + 1] };
        next_bad[i] = if matches!(b[i], b'\n' | b'\r' | b'<') { i } else { next_bad[i + 1] };
    }
    let mut links = Vec::new();
    let mut done = 0;
    for i in 0..n {
        let j = close[i];
        if i < done || j == NONE || b.get(j + 1..j + 3) != Some(b"(<") {
            continue;
        }
        let t0 = j + 3;
        let gt = next_gt[t0.min(n)];
        // An address never holds a line break or `<`: a link left unfinished does not run on
        // into the next one.
        if gt == NONE || b.get(gt + 1) != Some(&b')') || next_bad[t0.min(n)] < gt {
            continue;
        }
        let image = i > 0 && b[i - 1] == b'!';
        let target = &text[t0..gt];
        if !image && !target.get(..5).is_some_and(|p| p.eq_ignore_ascii_case("file:")) {
            continue;
        }
        links.push(AttachmentLink { span: if image { i - 1 } else { i }..gt + 2, image, target: t0..gt });
        done = gt + 2;
    }
    links
}

/// The `[Attached local files]` block for the agent (attachments spec 3.6), or none.
pub fn files_block(files: &[PathBuf]) -> Option<String> {
    if files.is_empty() {
        return None;
    }
    let mut block = String::from(
        "[Attached local files]\n\
         Files attached to the message above. They are copies made when it was sent.\n\
         Read them with your file-reading tool or a read-only command when the task needs them. Do not unpack\n\
         archives or run attached programs unless the user asks. Absolute paths:\n",
    );
    for path in files {
        let size = fs::metadata(path).map(|m| m.len()).unwrap_or_default();
        block.push_str(&format!("- {} ({}, {})\n", path.display(), kind_label(path), format_size(size)));
    }
    Some(block)
}

/// Find existing local images referenced by Markdown images, preserving order.
///
/// Returned paths retain their native spelling; canonical paths are used only
/// for deduplication, so Windows callers do not receive verbatim path prefixes.
pub fn extract_image_paths(text: &str) -> Vec<PathBuf> {
    let mut images = Vec::new();
    let mut seen = HashSet::new();
    let mut offset = 0;
    while let Some(relative) = text[offset..].find("![") {
        let start = offset + relative;
        offset = start + 2;
        if text.as_bytes()[..start].iter().rev().take_while(|&&byte| byte == b'\\').count() % 2 == 1 {
            continue;
        }
        let Some((target, end)) = image_target(text, offset) else {
            continue;
        };
        offset = end;
        let Some(path) = existing_image_path(target) else {
            continue;
        };
        let canonical = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
        #[cfg(windows)]
        let key = canonical.to_string_lossy().to_lowercase();
        #[cfg(not(windows))]
        let key = canonical;
        if seen.insert(key) {
            images.push(path);
        }
    }
    images
}

/// `start` is the first byte of the alt text, immediately after `![`.
fn image_target(text: &str, start: usize) -> Option<(&str, usize)> {
    let bytes = text.as_bytes();
    let mut cursor = start;
    let mut brackets = 1_u32;
    while cursor < bytes.len() {
        match bytes[cursor] {
            b'\\' if bytes.get(cursor + 1).is_some_and(|byte| b"\\[]".contains(byte)) => cursor += 2,
            b'[' => {
                brackets += 1;
                cursor += 1;
            }
            b']' => {
                brackets -= 1;
                cursor += 1;
                if brackets == 0 {
                    break;
                }
            }
            _ => cursor += 1,
        }
    }
    if brackets != 0 || bytes.get(cursor) != Some(&b'(') {
        return None;
    }
    cursor += 1;
    while bytes.get(cursor).is_some_and(u8::is_ascii_whitespace) {
        cursor += 1;
    }
    if bytes.get(cursor) == Some(&b'<') {
        let target_start = cursor + 1;
        let close = text[target_start..].find('>')? + target_start;
        let mut end = close + 1;
        while bytes.get(end).is_some_and(u8::is_ascii_whitespace) {
            end += 1;
        }
        if bytes.get(end) != Some(&b')') {
            end = skip_title(bytes, end)?;
        }
        return (bytes.get(end) == Some(&b')')).then_some((&text[target_start..close], end + 1));
    }
    let target_start = cursor;
    let mut parentheses = 0_u32;
    while cursor < bytes.len() {
        match bytes[cursor] {
            b'(' => parentheses += 1,
            b')' if parentheses == 0 => return Some((text[target_start..cursor].trim(), cursor + 1)),
            b')' => parentheses -= 1,
            _ => {}
        }
        cursor += 1;
    }
    None
}

fn skip_title(bytes: &[u8], mut cursor: usize) -> Option<usize> {
    let delimiter = *bytes.get(cursor)?;
    if !matches!(delimiter, b'\'' | b'"') {
        return None;
    }
    cursor += 1;
    while cursor < bytes.len() {
        match bytes[cursor] {
            b'\\' => cursor += 2,
            byte if byte == delimiter => {
                cursor += 1;
                while bytes.get(cursor).is_some_and(u8::is_ascii_whitespace) {
                    cursor += 1;
                }
                return Some(cursor);
            }
            _ => cursor += 1,
        }
    }
    None
}

fn existing_image_path(target: &str) -> Option<PathBuf> {
    existing_image_path_with(target, Path::is_file)
}

fn existing_image_path_with(target: &str, is_file: impl Fn(&Path) -> bool) -> Option<PathBuf> {
    if is_network_or_device_path(target) {
        return None;
    }
    let path = local_path(target);
    if let Some(path) = path.filter(|path| is_image_path(path) && is_file(path)) {
        return Some(path);
    }
    // A raw destination can optionally end in a Markdown image title.
    for (index, byte) in target.bytes().enumerate() {
        if byte.is_ascii_whitespace() {
            let suffix = target[index..].trim_start();
            if let Some(end) = skip_title(suffix.as_bytes(), 0)
                && end == suffix.len()
            {
                let path = local_path(target[..index].trim())?;
                if is_image_path(&path) && is_file(&path) {
                    return Some(path);
                }
            }
        }
    }
    None
}

fn local_path(target: &str) -> Option<PathBuf> {
    if target.is_empty() || is_network_or_device_path(target) {
        return None;
    }
    if target.get(..5).is_some_and(|prefix| prefix.eq_ignore_ascii_case("file:")) {
        let remainder = target[5..].strip_prefix("//")?;
        let (authority, url_path) = remainder.split_once('/')?;
        if !authority.is_empty() && !authority.eq_ignore_ascii_case("localhost") {
            return None;
        }
        let url_path = url_path.split(['?', '#']).next()?;
        let decoded = percent_decode(&format!("/{url_path}"))?;
        if decoded.starts_with("//") || decoded.starts_with("/\\") {
            // Do not allow an empty URL authority to conceal a remote share.
            return None;
        }
        #[cfg(windows)]
        let decoded = if decoded.as_bytes().get(2) == Some(&b':')
            && decoded.as_bytes().get(1).is_some_and(u8::is_ascii_alphabetic)
        {
            decoded[1..].to_owned()
        } else {
            decoded
        };
        let path = PathBuf::from(decoded);
        return path.is_absolute().then_some(path);
    }
    // A drive letter is the only supported colon prefix besides file URLs.
    // This prevents treating remote URLs or shell-style schemes as files.
    if let Some(colon) = target.find(':') {
        let bytes = target.as_bytes();
        if colon != 1
            || !bytes[0].is_ascii_alphabetic()
            || !bytes.get(2).is_some_and(|byte| matches!(byte, b'/' | b'\\'))
        {
            return None;
        }
    }
    Some(PathBuf::from(target))
}

fn percent_decode(value: &str) -> Option<String> {
    let bytes = value.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut cursor = 0;
    while cursor < bytes.len() {
        if bytes[cursor] == b'%' {
            let high = char::from(*bytes.get(cursor + 1)?).to_digit(16)?;
            let low = char::from(*bytes.get(cursor + 2)?).to_digit(16)?;
            decoded.push((high * 16 + low) as u8);
            cursor += 3;
        } else {
            decoded.push(bytes[cursor]);
            cursor += 1;
        }
    }
    let decoded = String::from_utf8(decoded).ok()?;
    (!decoded.chars().any(char::is_control)).then_some(decoded)
}

#[cfg(test)]
mod tests {
    use super::*;

    const REJECTED_DESTINATIONS: &[&str] = &[
        r"\\서버\공유\a.png",
        "//서버/공유/a.png",
        r"\/서버/공유/a.png",
        r"/\서버/공유/a.png",
        r"\\?\UNC\서버\공유\a.png",
        r"\\?\C:\a.png",
        r"\??\UNC\server\share\a.png",
        "%5C??%5CUNC%5Cserver%5Cshare%5Ca.png",
        r"\%3F%3F\UNC\server\share\a.png",
        r"\??\C:\a.png",
        r"\\.\pipe\a.png",
        "//?/C:/a.png",
        "//./pipe/a.png",
        "file://서버/공유/a.png",
        "FILE://server/a.png",
        "file://server",
        "file:////서버/공유/a.png",
        r"file:///\\서버\공유\a.png",
        "file://localhost//server/a.png",
        "file://localhost/%5Cserver/a.png",
        "%5C%5Cserver/share/a.png",
        "%5c%2Fserver/share/a.png",
        "%2F%5Cserver/share/a.png",
        "%2f%2fserver/share/a.png",
        "file:///%5C%5Cserver/share/a.png",
        "file:///%2Fserver/share/a.png",
        "%66ile:%2f%2fserver/a.png",
        "%5C%5Cserver/bad%ZZ.png",
        "a%00.png",
        "a%0A.png",
        "a%7F.png",
        "a%C2%85.png",
        "a\0.png",
        "a\n.png",
        r#"\\server\share\a.png "caption""#,
        r#"file://server/share/a.png 'caption'"#,
    ];

    #[test]
    fn attachment_badges_hide_only_the_copy_prefix_inside_the_attachment_root() {
        let root = PathBuf::from("attachments");
        let roots = vec![root.clone()];
        for (name, expected) in [
            ("1798022771422-0-메모.txt", "메모.txt"),
            ("1798022771422-12-1-2-메모.txt", "1-2-메모.txt"),
            ("1-2-메모.txt", "1-2-메모.txt"),
            ("179802277142-0-note.txt", "179802277142-0-note.txt"),
            ("17980227714222-0-note.txt", "17980227714222-0-note.txt"),
            ("1798022771422-no-note.txt", "1798022771422-no-note.txt"),
            ("1798022771422--note.txt", "1798022771422--note.txt"),
        ] {
            let path = root.join("2026-12").join(name);
            assert_eq!(attachment_badge_name_in(name, &path, &roots), expected);
            assert_eq!(attachment_badge_name_in(name, &PathBuf::from("elsewhere").join(name), &roots), name);
            assert_eq!(attachment_badge_name_in("already the original.txt", &path, &roots), "already the original.txt");
        }
        let name = "1798022771422-0-메모.txt";
        let path = root.join("2026-12").join(name);
        assert_eq!(
            attachment_badge_name_in("1798022771422-0-original.txt", &path, &roots),
            "1798022771422-0-original.txt"
        );
        assert_eq!(attachment_badge_name_in(name, &root.join("..").join(name), &roots), name);
        assert_eq!(attachment_badge_name_in(&format!("{name}:L42"), &path, &roots), "메모.txt:L42");
        let encoded = "1798022771422-0-%EB%A9%94%EB%AA%A8.txt";
        assert_eq!(attachment_badge_name_in(encoded, &path, &roots), "%EB%A9%94%EB%AA%A8.txt");
    }

    /// qa: a copy on a remote backend showed `{ms}-{n}-` in its badge. Its place says what it is,
    /// on any OS; any other place keeps the name whole.
    #[test]
    fn a_remote_copy_is_known_by_its_place() {
        let name = "1798022771422-0-메모.txt";
        for url in [
            format!("file:///home/u/.ai-graph-attachments/2026-12/{name}"),
            "file:///home/u/.ai-graph-attachments/2026-12/1798022771422-0-%EB%A9%94%EB%AA%A8.txt".to_string(),
            format!("file:///C:/Users/u/AppData/Roaming/ai-graph-attachments/2026-01/{name}"),
            format!("file:///tmp/ai-graph-attachments/2026-12/{name}#L3"),
        ] {
            assert_eq!(remote_copy_name(&url).as_deref(), Some(name), "{url}");
            assert_eq!(copy_badge(name, name), "메모.txt");
        }
        for url in [
            format!("file:///home/u/attachments/2026-12/{name}"),
            format!("file:///home/u/-attachments/2026-12/{name}"),
            format!("file:///home/u/.ai-graph-attachments/2026-13/{name}"),
            format!("file:///home/u/.ai-graph-attachments/26-12-1/{name}"),
            format!("file:///home/u/.ai-graph-attachments/2026-12/sub/{name}"),
            format!("file:///home/u/.ai-graph-attachments/2026-12/../2026-12/{name}"),
            format!("https://h/.ai-graph-attachments/2026-12/{name}"),
            format!("/home/u/.ai-graph-attachments/2026-12/{name}"),
        ] {
            assert_eq!(remote_copy_name(&url), None, "{url}");
        }
        // Only the copy's own prefix goes: a label that names something else stays.
        assert_eq!(copy_badge("보고서", name), "보고서");
        assert_eq!(copy_badge("1-2-메모.txt", "1-2-메모.txt"), "1-2-메모.txt");
    }

    #[test]
    fn network_or_device_destinations_are_rejected_on_every_os() {
        for raw in REJECTED_DESTINATIONS {
            assert!(is_network_or_device_path(raw), "{raw:?}");
            assert!(local_path(raw).is_none(), "{raw:?}");
        }
    }

    #[test]
    fn local_destinations_stay_local_and_percent_escapes_are_decoded_once() {
        for raw in [
            "file:///C:/a.png",
            "file:///home/me/a.png",
            "file://localhost/home/me/a.png",
            "FILE://LOCALHOST/C:/a.png",
            "file:///tmp/a.png",
            "/home/me/a.png",
            r"C:\a.png",
            "C:/a.png",
            "a.png",
            "folder/a.png",
            "한글 폴더/a.png",
            "literal %.png",
            "literal%20.png",
            "%255C%255Cserver/a.png",
            "file:///%255C%255Cserver/a.png",
        ] {
            assert!(!is_network_or_device_path(raw), "{raw:?}");
        }
    }

    #[test]
    fn rejected_destinations_never_probe_the_filesystem() {
        let calls = std::cell::Cell::new(0);
        for raw in REJECTED_DESTINATIONS {
            assert!(
                existing_image_path_with(raw, |_| {
                    calls.set(calls.get() + 1);
                    true
                })
                .is_none(),
                "{raw:?}"
            );
        }
        assert_eq!(calls.get(), 0);
        assert_eq!(
            existing_image_path_with("a.png", |_| {
                calls.set(calls.get() + 1);
                true
            }),
            Some(PathBuf::from("a.png"))
        );
        assert_eq!(calls.get(), 1);
    }

    #[test]
    fn messages_with_network_or_device_images_have_no_attachments() {
        let message = r"![unc](\\서버\공유\a.png) ![url](file://서버/공유/a.png) ![hidden](file:///%5C%5Cserver/a.png)";
        assert!(extract_image_paths(message).is_empty());
        for raw in REJECTED_DESTINATIONS {
            assert!(extract_image_paths(&format!("![a](<{raw}>)")).is_empty(), "{raw:?}");
        }
    }

    #[test]
    fn a_remote_backends_upload_path_stays_its_own_absolute_path() {
        let message = compose_message_with_images("see", &[PathBuf::from("/home/me/.ai-graph/attachments/a b.png")]);
        assert!(message.ends_with("![a b.png](<file:///home/me/.ai-graph/attachments/a%20b.png>)"), "{message}");
    }

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            static SEQUENCE: AtomicU64 = AtomicU64::new(0);
            let directory = std::env::temp_dir().join(format!(
                "ai-graph-attachments-test-{}-{}-{}",
                std::process::id(),
                SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos(),
                SEQUENCE.fetch_add(1, Ordering::Relaxed),
            ));
            fs::create_dir_all(&directory).unwrap();
            Self(directory)
        }

        fn file(&self, name: &str) -> PathBuf {
            let path = self.0.join(name);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            fs::write(&path, b"test image").unwrap();
            path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn supported_image_extensions_are_case_insensitive() {
        for name in ["a.PNG", "b.JpG", "c.jpeg", "d.webp", "e.GIF", "f.bmp"] {
            assert!(is_image_path(Path::new(name)), "{name}");
        }
        for name in ["no-extension", "a.txt", "a.png.exe", ".png"] {
            assert!(!is_image_path(Path::new(name)), "{name}");
        }
    }

    #[test]
    fn saves_unique_files_and_validates_extensions_before_writing() {
        let directory = TempDir::new();
        let nested = directory.0.join("clipboard");
        let first = save_bytes_in(&nested, "PNG", b"first image").unwrap();
        let second = save_bytes_in(&nested, ".png", b"second image").unwrap();
        assert_ne!(first, second);
        assert!(first.file_name().unwrap().to_string_lossy().starts_with("paste-"));
        assert_eq!(first.extension().unwrap(), "png");
        assert_eq!(fs::read(&first).unwrap(), b"first image");
        assert_eq!(fs::read(&second).unwrap(), b"second image");
        let invalid_dir = directory.0.join("invalid");
        for extension in ["", "txt", "../png", "png/../../escape", "png.exe"] {
            assert!(save_bytes_in(&invalid_dir, extension, b"bad").is_err());
        }
        assert!(!invalid_dir.exists());
    }

    #[test]
    fn composed_messages_round_trip_korean_spaces_parentheses_and_url_characters() {
        let directory = TempDir::new();
        let paths =
            vec![directory.file("한글 폴더 (one)/사진 [붙여넣기] (1).PNG"), directory.file("literal %20 #1.bmp")];
        let message = compose_message_with_images("이미지를 확인해 주세요.  \n", &paths);
        assert!(message.starts_with("이미지를 확인해 주세요.\n\n!["));
        assert!(message.contains("file:///"));
        assert!(message.contains("%20"));
        assert!(message.contains("%28"));
        assert!(message.contains("%25"));
        assert!(message.contains("%23"));
        assert!(message.contains("\\[붙여넣기\\]"));
        assert_eq!(extract_image_paths(&message), paths);
        assert_eq!(compose_message_with_images("  keep whitespace  ", &[]), "  keep whitespace  ");
        assert!(compose_message_with_images("", &paths).starts_with("!["));
    }

    #[test]
    fn extracts_angle_raw_balanced_paths_and_deduplicates_aliases() {
        let directory = TempDir::new();
        let first = directory.file("폴더 (공백)/첫 이미지.png");
        let second = directory.file("second (image).jpg");
        let third = directory.file("literal%20.webp");
        let message = format!(
            "![첫 번째](<{}>)\n![second]({})\n![literal]({})\n{}\n![duplicate](<{}>)",
            first.display(),
            second.display(),
            third.display(),
            compose_message_with_images("", std::slice::from_ref(&first)),
            first.parent().unwrap().join(".").join(first.file_name().unwrap()).display(),
        );
        assert_eq!(extract_image_paths(&message), vec![first, second, third]);
    }

    #[test]
    fn extracts_file_urls_with_percent_encoding_and_localhost() {
        let directory = TempDir::new();
        let path = directory.file("파일 이름 (URL).jpeg");
        let message = compose_message_with_images("", std::slice::from_ref(&path));
        let localhost = message.replace("file:///", "FILE://localhost/");
        assert_eq!(extract_image_paths(&localhost), vec![path]);
    }

    #[test]
    fn excludes_missing_non_image_remote_and_malformed_destinations() {
        let directory = TempDir::new();
        let text_file = directory.file("notes.txt");
        let image_directory = directory.0.join("directory.png");
        fs::create_dir_all(&image_directory).unwrap();
        let image = directory.file("existing.png");
        let message = format!(
            "![missing](<{}>) ![text](<{}>) ![directory](<{}>) \n\
             ![remote](https://example.com/a.png) ![remote-file](file://server/a.png) \n\
             ![bad-escape](file:///bad%ZZ.png) ![bad-utf8](file:///bad%FF.png) \n\
             ![nul](file:///bad%00.png) \\![escaped](<{}>) ![unclosed](<{}>",
            directory.0.join("missing.png").display(),
            text_file.display(),
            image_directory.display(),
            image.display(),
            image.display(),
        );
        assert!(extract_image_paths(&message).is_empty());
        for remote in [
            "https://example.com/a.png",
            "file://server/a.png",
            "file:////server/share/a.png",
            "file:///%5Cserver/share/a.png",
        ] {
            assert!(local_path(remote).is_none(), "{remote}");
        }
    }

    #[test]
    fn accepts_optional_markdown_image_titles() {
        let directory = TempDir::new();
        let first = directory.file("first image.gif");
        let second = directory.file("second.bmp");
        let message = format!("![first](<{}> \"caption\") ![second]({} 'caption')", first.display(), second.display());
        assert_eq!(extract_image_paths(&message), vec![first, second]);
    }

    // ── Files (attachments spec 6, F1–F5, F7, F12, 5a) ──

    #[test]
    fn f1_kinds_by_extension_then_by_the_first_8_kb() {
        let d = TempDir::new();
        let write = |name: &str, bytes: &[u8]| {
            let p = d.0.join(name);
            fs::write(&p, bytes).unwrap();
            p
        };
        assert_eq!(kind_label(&write("a.PDF", b"x")), "PDF");
        assert_eq!(kind_label(&write("a.png", b"x")), "image");
        for ext in ["zip", "tar", "gz", "tgz", "7z", "rar"] {
            assert_eq!(kind_label(&write(&format!("a.{ext}"), b"x")), "archive", "{ext}");
        }
        for ext in ["docx", "xlsx", "pptx", "hwp", "hwpx"] {
            assert_eq!(kind_label(&write(&format!("a.{ext}"), b"x")), "office document", "{ext}");
        }
        assert_eq!(kind_label(&write("main.rs", "fn main() {} // 한글".as_bytes())), "text");
        assert_eq!(kind_label(&write("noext", b"plain")), "text");
        assert_eq!(kind_label(&write("empty.bin", b"")), "text");
        assert_eq!(kind_label(&write("a.dat", &[0xff, 0xfe, 0x00, 0x01])), "binary");
        assert_eq!(kind_label(&write("nul.txt", b"a\0b")), "binary");
        // A character cut at 8 KB is still text; bad bytes later than 8 KB are not looked at.
        let mut cut = vec![b'a'; 8191];
        cut.extend_from_slice("가".as_bytes());
        assert_eq!(kind_label(&write("cut.log", &cut)), "text");
        let mut late = vec![b'a'; 9000];
        late.push(0xff);
        assert_eq!(kind_label(&write("late.log", &late)), "text");
        assert_eq!(kind_label(&d.0.join("missing.xyz")), "binary");
        assert_eq!(format_size(0), "0 B");
        assert_eq!(format_size(1023), "1023 B");
        assert_eq!(format_size(14 * 1024), "14.0 KB");
        assert_eq!(format_size(1_258_291), "1.2 MB");
        assert_eq!(format_size(8 * 1024 * 1024), "8.0 MB");
    }

    fn fake_probe(path: &Path) -> Probe {
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        match name.as_str() {
            "dir" => Probe::Folder,
            "fifo" => Probe::Other,
            "gone" => Probe::Missing,
            _ => {
                let mb: u64 = name.split('-').next().and_then(|n| n.parse().ok()).unwrap_or(0);
                Probe::File(mb * 1024 * 1024)
            }
        }
    }

    #[test]
    fn f2_admit_refuses_by_the_rules_and_groups_the_notice() {
        let p = |s: &str| PathBuf::from(format!("/x/{s}"));
        let got = admit(&[], vec![p("dir"), p("fifo"), p("21-big.pdf"), p("0-empty.txt"), p("1-a.png")], fake_probe);
        assert_eq!(got.files, vec![(p("0-empty.txt"), 0)]);
        assert_eq!(got.images, vec![p("1-a.png")]);
        assert_eq!(
            got.refused,
            vec![(p("dir"), Refusal::Folder), (p("fifo"), Refusal::NotAllowed), (p("21-big.pdf"), Refusal::TooBig)]
        );
        assert_eq!(got.notice().unwrap(), "파일 3개를 첨부하지 못했어요: 폴더 1, 첨부할 수 없는 파일 1, 20MB 초과 1");
        // Network and device paths never reach the probe.
        let got = admit(&[], vec![PathBuf::from(r"\\server\share\a.txt"), PathBuf::from("//server/a.txt")], |_| {
            panic!("probed")
        });
        assert_eq!(got.refused.len(), 2);
        // The 11th, and what passes 50 MB in all.
        let have: Vec<(PathBuf, u64)> = (0..9).map(|i| (p(&format!("0-h{i}")), 0)).collect();
        let got = admit(&have, vec![p("0-ten"), p("0-eleven")], fake_probe);
        assert_eq!(got.files.len(), 1);
        assert_eq!(got.refused, vec![(p("0-eleven"), Refusal::TooMany)]);
        assert_eq!(got.notice().unwrap(), "한 번에 10개까지 첨부할 수 있어요");
        let got = admit(&[], vec![p("20-a"), p("20-b"), p("20-c")], fake_probe);
        assert_eq!(got.files.len(), 2);
        assert_eq!(got.notice().unwrap(), "첨부한 파일이 모두 50MB를 넘어요");
        // The same path twice is one, without a notice; single refusals say what it was.
        let got = admit(&[(p("1-a.txt"), 1)], vec![p("1-a.txt"), p("1-a.txt")], fake_probe);
        assert!(got.files.is_empty() && got.notice().is_none());
        assert_eq!(
            admit(&[], vec![p("dir")], fake_probe).notice().unwrap(),
            "폴더는 첨부할 수 없어요. 안의 파일을 골라 주세요"
        );
        assert_eq!(admit(&[], vec![p("fifo")], fake_probe).notice().unwrap(), "이 파일은 첨부할 수 없어요");
        assert_eq!(
            admit(&[], vec![p("21-big.pdf")], fake_probe).notice().unwrap(),
            "21-big.pdf은(는) 20MB보다 커서 첨부할 수 없어요"
        );
        assert_eq!(admit(&[], vec![p("gone")], fake_probe).notice().unwrap(), "gone을(를) 읽지 못했어요");
        // The real probe: a folder and an empty file.
        let d = TempDir::new();
        let empty = d.0.join("empty");
        fs::write(&empty, b"").unwrap();
        assert_eq!(probe(&d.0), Probe::Folder);
        assert_eq!(probe(&empty), Probe::File(0));
        assert_eq!(probe(&d.0.join("missing")), Probe::Missing);
    }

    #[test]
    fn f3_names_are_cleaned() {
        assert_eq!(sanitize_name(r"..\..\보고서 (최종).pdf"), "_.._보고서 (최종).pdf");
        assert_eq!(sanitize_name("   "), "file");
        assert_eq!(sanitize_name(""), "file");
        assert_eq!(sanitize_name("..."), "file");
        assert_eq!(sanitize_name("a/b.txt"), "a_b.txt");
        assert_eq!(sanitize_name("C:evil\u{202E}gpj.exe"), "C_evilgpj.exe");
        assert_eq!(sanitize_name("a\u{200B}b\tc.txt"), "ab_c.txt");
        assert_eq!(sanitize_name("what?<is>|this*\".md"), "what__is__this__.md");
        let long = format!("{}.pdf", "가".repeat(100));
        let cleaned = sanitize_name(&long);
        assert!(cleaned.chars().count() <= 80);
        assert!(cleaned.ends_with("가.pdf"));
        assert_eq!(sanitize_name(&"x".repeat(100)).chars().count(), 80);
    }

    #[test]
    fn f3_copies_are_made_at_send_and_all_or_nothing() {
        let d = TempDir::new();
        let src = d.0.join("src");
        let dest = d.0.join("dest");
        fs::create_dir_all(&src).unwrap();
        fs::create_dir_all(&dest).unwrap();
        let a = src.join("보고서 (최종).pdf");
        let b = src.join(".env");
        fs::write(&a, b"v1").unwrap();
        fs::write(&b, b"SECRET=1").unwrap();
        let copies = copy_all_into(&dest, &[a.clone(), b.clone()]).unwrap();
        let names: Vec<String> = copies.iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect();
        assert!(names[0].ends_with("-0-보고서 (최종).pdf"), "{names:?}");
        assert!(names[1].ends_with("-1-env"), "{names:?}");
        // The copy keeps what was sent.
        fs::write(&a, b"v2 changed").unwrap();
        assert_eq!(fs::read(&copies[0]).unwrap(), b"v1");
        // A file gone meanwhile: nothing stays from this send, and the failing one is named.
        let before = fs::read_dir(&dest).unwrap().count();
        let gone = src.join("gone.txt");
        let err = copy_all_into(&dest, &[a.clone(), gone]).unwrap_err();
        assert_eq!(err.index, 1);
        assert!(err.reason.contains("파일이 없어요"), "{}", err.reason);
        assert_eq!(fs::read_dir(&dest).unwrap().count(), before);
        // Grown past 20 MB since it was picked.
        let big = src.join("big.bin");
        fs::File::create(&big).unwrap().set_len(MAX_FILE_BYTES + 1).unwrap();
        let err = copy_all_into(&dest, &[a, big]).unwrap_err();
        assert_eq!((err.index, err.reason.as_str()), (1, "20MB를 넘어요"));
        assert_eq!(fs::read_dir(&dest).unwrap().count(), before);
        // An empty file is copied too.
        let empty = src.join("empty");
        fs::write(&empty, b"").unwrap();
        assert_eq!(fs::read(&copy_all_into(&dest, &[empty]).unwrap()[0]).unwrap(), b"");
    }

    #[test]
    fn f3_the_month_folder_falls_back_when_the_sibling_cannot_be_made() {
        let d = TempDir::new();
        let month = chrono::Local::now().format("%Y-%m").to_string();
        let got = month_dir_in(&d.0.join("store-attachments"), &d.0.join("fallback")).unwrap();
        assert_eq!(got, d.0.join("store-attachments").join(&month));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(d.0.join("store-attachments")).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700);
        }
        // A file where the sibling folder would be: it can't be made.
        fs::write(d.0.join("blocked"), b"").unwrap();
        let got = month_dir_in(&d.0.join("blocked"), &d.0.join("fallback")).unwrap();
        assert_eq!(got, d.0.join("fallback").join(&month));
        assert!(got.is_dir());
    }

    #[test]
    fn f4_only_links_into_an_attachments_folder_are_attachments() {
        let d = TempDir::new();
        let root = d.0.join("store-attachments");
        fs::create_dir_all(root.join("2026-12")).unwrap();
        let inside = root.join("2026-12").join("1-0-보고서 (최종).pdf");
        fs::write(&inside, b"x").unwrap();
        let outside = d.0.join("mine.txt");
        fs::write(&outside, b"x").unwrap();
        let picture = root.join("2026-12").join("a.png");
        fs::write(&picture, b"x").unwrap();
        let roots = vec![fs::canonicalize(&root).unwrap()];
        let message = compose_message("봐 줘", std::slice::from_ref(&picture), &[inside.clone(), outside.clone()]);
        // The picture is an image link, the outside file is the user's own link.
        assert_eq!(extract_attachment_paths_in(&message, &roots), vec![inside.clone()]);
        assert_eq!(extract_image_paths(&message), vec![picture]);
        // Written by hand: plain paths, network shares, `..` out of the folder, the folder itself,
        // escaped links and missing files are not attachments; the same file twice is one.
        let up = root.join("2026-12").join("..").join("..").join("mine.txt");
        // A file URL as written by hand: `file:///C:/…` on Windows, `file:///home/…` elsewhere.
        let url = |p: &Path| {
            let s = p.display().to_string().replace('\\', "/");
            if s.starts_with('/') { format!("file://{s}") } else { format!("file:///{s}") }
        };
        let text = format!(
            "[a]({}) [b](file://server/share/x.txt) [c](<file:///%5C%5Cserver/x.txt>) [d](<{}>) [e](<{}>) \\[f](<{}>) [g](<{}/gone.txt>) [h](<{}>) [i](<{}>)",
            inside.display(),
            url(&up),
            url(&root),
            url(&inside),
            url(&root),
            url(&inside),
            url(&inside).replacen("file://", "FILE://localhost", 1),
        );
        assert_eq!(extract_attachment_paths_in(&text, &roots), vec![inside]);
        assert!(extract_attachment_paths_in("[x](<file:///etc/passwd>)", &roots).is_empty());
    }

    #[test]
    fn f5_the_files_block_says_kind_and_size() {
        let d = TempDir::new();
        let pdf = d.0.join("1-0-report.pdf");
        fs::write(&pdf, vec![0u8; 1_258_291]).unwrap();
        let rs = d.0.join("1-1-main.rs");
        fs::write(&rs, vec![b'a'; 14 * 1024]).unwrap();
        assert!(files_block(&[]).is_none());
        let block = files_block(&[pdf.clone(), rs.clone()]).unwrap();
        assert_eq!(
            block,
            format!(
                "[Attached local files]\n\
                 Files attached to the message above. They are copies made when it was sent.\n\
                 Read them with your file-reading tool or a read-only command when the task needs them. Do not unpack\n\
                 archives or run attached programs unless the user asks. Absolute paths:\n\
                 - {} (PDF, 1.2 MB)\n\
                 - {} (text, 14.0 KB)\n",
                pdf.display(),
                rs.display()
            )
        );
    }

    #[test]
    fn f7_names_that_may_hold_secrets() {
        for name in [
            ".env",
            ".ENV",
            ".env.local",
            "id_rsa",
            "id_ed25519",
            "a.pem",
            "b.KEY",
            "c.p12",
            "d.pfx",
            "credentials.json",
            "credentials-prod.json",
            "pw.kdbx",
        ] {
            assert!(looks_secret(name), "{name}");
        }
        for name in
            ["env", "my.env.txt", "id_rsa.pub", ".pem", "keys.txt", "credentials.yaml", "notes.json", "보고서.pdf"]
        {
            assert!(!looks_secret(name), "{name}");
        }
    }

    #[test]
    fn f12_spaces_and_parentheses_survive_the_link() {
        let d = TempDir::new();
        let root = d.0.join("att");
        fs::create_dir_all(&root).unwrap();
        let file = root.join("1-0-보고서 (최종) [1].pdf");
        fs::write(&file, b"x").unwrap();
        let message = compose_message("", &[], std::slice::from_ref(&file));
        assert!(message.starts_with("[1-0-보고서 (최종) \\[1\\].pdf](<file:///"), "{message}");
        assert!(message.ends_with(">)"), "{message}");
        assert_eq!(extract_attachment_paths_in(&message, &[fs::canonicalize(&root).unwrap()]), vec![file]);
    }

    #[test]
    fn the_folder_is_the_stores_sibling() {
        #[cfg(windows)]
        assert_eq!(
            attachments_dir_for(Path::new(r"C:\Users\u\AppData\Roaming\ai-graph")),
            PathBuf::from(r"C:\Users\u\AppData\Roaming\ai-graph-attachments")
        );
        #[cfg(unix)]
        the_folder_is_the_stores_sibling_on_unix();
        let store = crate::store::test_store_root();
        assert!(!attachments_dir().starts_with(&store), "outside the store");
        assert_eq!(attachments_dir().parent(), store.parent());
    }

    #[cfg(unix)]
    fn the_folder_is_the_stores_sibling_on_unix() {
        assert_eq!(attachments_dir_for(Path::new("/home/u/.ai-graph")), PathBuf::from("/home/u/.ai-graph-attachments"));
        assert_eq!(
            attachments_dir_for(Path::new("/home/u/.ai-graph/")),
            PathBuf::from("/home/u/.ai-graph-attachments")
        );
        assert_eq!(attachments_dir_for(Path::new("/tmp/s/./store")), PathBuf::from("/tmp/s/store-attachments"));
        assert_eq!(attachments_dir_for(Path::new("/")), fallback_dir());
    }

    #[test]
    fn emptying_keeps_the_folder_and_whatever_links_point_at() {
        let d = TempDir::new();
        let att = d.0.join("att");
        let outside = d.0.join("outside");
        let month = att.join("2026-12");
        fs::create_dir_all(month.join("deep")).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(month.join("a.txt"), vec![0u8; 1000]).unwrap();
        fs::write(month.join("deep").join("b.txt"), vec![0u8; 24]).unwrap();
        fs::write(outside.join("keep.txt"), b"keep").unwrap();
        // Not the app's: a file and a folder not named `YYYY-MM` stay, and are not counted.
        fs::write(att.join("notes.txt"), vec![0u8; 5000]).unwrap();
        fs::create_dir_all(att.join("2026-1x")).unwrap();
        fs::write(att.join("2026-1x").join("c.txt"), b"c").unwrap();
        // A picture pasted into a message not sent yet.
        let pasted = month.join("paste-1-0.png");
        fs::write(&pasted, b"png").unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside, month.join("dir-link")).unwrap();
            std::os::unix::fs::symlink(outside.join("keep.txt"), month.join("file-link")).unwrap();
            // A link named like a month folder is not one.
            std::os::unix::fs::symlink(&outside, att.join("2026-11")).unwrap();
        }
        age(&att);
        let size = folder_size(&att);
        assert!((1027..1027 + 200).contains(&size), "only the month folders, links as themselves: {size}");
        empty_folder(&att, std::slice::from_ref(&pasted)).unwrap();
        assert!(att.is_dir());
        assert_eq!(fs::read_dir(&month).unwrap().count(), 1, "only the unsent picture is left");
        assert!(pasted.is_file());
        assert_eq!(folder_size(&att), 3);
        assert!(att.join("notes.txt").is_file() && att.join("2026-1x").join("c.txt").is_file());
        assert_eq!(fs::read(outside.join("keep.txt")).unwrap(), b"keep");
        // Nothing kept: the month folder goes too.
        empty_folder(&att, &[]).unwrap();
        assert!(!month.exists());
        // A missing folder is already empty; the folder itself being a link is left alone.
        empty_folder(&d.0.join("missing"), &[]).unwrap();
        #[cfg(unix)]
        {
            let linked = d.0.join("linked-att");
            std::os::unix::fs::symlink(&outside, &linked).unwrap();
            assert_eq!(folder_size(&linked), 0);
            assert!(empty_folder(&linked, &[]).is_err());
            assert_eq!(fs::read(outside.join("keep.txt")).unwrap(), b"keep");
        }
        // A store at `/` or `..` has the shared temp folder as its "sibling": never emptied.
        assert_eq!(emptiable(attachments_dir_for(Path::new("/"))), None);
        #[cfg(unix)]
        assert_eq!(emptiable(attachments_dir_for(Path::new("/a/.."))), None);
        assert!(emptiable_dir().is_some());
    }

    /// Sets everything under `dir` (links themselves untouched) a minute old, as files sent before.
    fn age(dir: &Path) {
        let old = SystemTime::now() - std::time::Duration::from_secs(60);
        for entry in fs::read_dir(dir).unwrap().flatten() {
            let path = entry.path();
            let meta = path.symlink_metadata().unwrap();
            if meta.is_dir() {
                age(&path);
            }
            if !meta.file_type().is_symlink() {
                let file =
                    if meta.is_dir() { fs::File::open(&path) } else { OpenOptions::new().write(true).open(&path) };
                if let Ok(file) = file {
                    let _ = file.set_modified(old);
                }
            }
        }
    }

    /// Review 465, A1: a link left unfinished does not take the next attachment with it.
    #[test]
    fn an_unfinished_link_does_not_swallow_the_next() {
        let doc = PathBuf::from("/tmp/a.pdf");
        for start in ["[문서](<file:///home/u/old", "![그림](<", "[x](<file:///a\n"] {
            let text = compose_message(start, &[], std::slice::from_ref(&doc));
            let links = attachment_links(&text);
            assert_eq!(links.len(), 1, "{start:?}: {links:?}");
            assert_eq!(&text[links[0].span.clone()], "[a.pdf](<file:///tmp/a.pdf>)", "{start:?}");
        }
        assert!(attachment_links("[a](<file:///x\ny>)").is_empty(), "a line break in the address");
        assert!(attachment_links("[a](<file:///x<y>)").is_empty(), "a `<` in the address");
        let many = "[a](<file:///x<".repeat(200_000);
        assert!(attachment_links(&many).is_empty());
    }

    /// Review 465, A2: files made after emptying began stay.
    #[test]
    fn emptying_leaves_what_came_meanwhile() {
        let d = TempDir::new();
        let att = d.0.join("att");
        let month = att.join("2026-12");
        fs::create_dir_all(&month).unwrap();
        for i in 0..50 {
            fs::write(month.join(format!("old-{i}.txt")), b"x").unwrap();
        }
        age(&att);
        // Just written: a copy of a message being sent while the folder empties.
        let fresh = month.join("1-0-new.pdf");
        fs::write(&fresh, b"new").unwrap();
        empty_folder(&att, &[]).unwrap();
        assert!(fresh.is_file());
        assert_eq!(fs::read_dir(&month).unwrap().count(), 1);
    }

    /// Review 465, A6: the app hears once that attachments went to the temp folder.
    #[test]
    fn falling_back_is_told_once() {
        let d = TempDir::new();
        fs::write(d.0.join("blocked"), b"").unwrap();
        month_dir_in(&d.0.join("blocked"), &d.0.join("fallback")).unwrap();
        // Another test may have fallen back first in this process; then it was told already.
        if let Some(notice) = take_fallback_notice() {
            assert!(notice.contains("임시 폴더") && notice.contains("다시 켜면 지워질 수 있어요"), "{notice}");
        }
        month_dir_in(&d.0.join("blocked"), &d.0.join("fallback")).unwrap();
        assert_eq!(take_fallback_notice(), None);
    }

    /// Review 460, 1: a `[` that is not an attachment link keeps its text, and long texts with
    /// many `[` take one pass.
    #[test]
    fn only_whole_links_are_links_and_finding_them_is_linear() {
        let file = |text: &str| compose_message(text, &[], &[PathBuf::from("/tmp/a.pdf")]);
        let links = attachment_links(&file("[중요] 이 파일 봐 줘"));
        assert_eq!(links.len(), 1);
        let text = file("arr[0] 이 왜 0이야? [x](<https://a.b>) \\[y](<file:///z>)");
        let links = attachment_links(&text);
        assert_eq!(links.len(), 1, "{links:?}");
        assert_eq!(&text[links[0].span.clone()], "[a.pdf](<file:///tmp/a.pdf>)");
        let pic = compose_message("", &[PathBuf::from("/tmp/p q.png")], &[]);
        let links = attachment_links(&pic);
        assert!(links.len() == 1 && links[0].image && links[0].span == (0..pic.len()));
        assert!(attachment_links("[a](<file:///x>").is_empty(), "no `>)`");
        assert!(attachment_links("[a] (<file:///x>)").is_empty(), "not right after `]`");
        // 4 MB of `[`, of `[x](<` without an end, and of `]`: a quadratic scan would take minutes.
        for unit in ["[", "[x](<", "]", "[a](<file:"] {
            let big = unit.repeat(4 * 1024 * 1024 / unit.len());
            let started = std::time::Instant::now();
            assert!(attachment_links(&big).is_empty());
            assert!(extract_attachment_paths_in(&big, &[]).is_empty());
            assert!(started.elapsed() < std::time::Duration::from_secs(20), "{unit}: {:?}", started.elapsed());
        }
    }

    /// Review 460, 2: copies, uploads and pastes are `0600`, folders `0700`; a looser app folder
    /// is narrowed; a fallback that is a link is not used.
    #[cfg(unix)]
    #[test]
    fn copies_are_private_and_a_linked_fallback_is_refused() {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        let d = TempDir::new();
        let primary = d.0.join("store-attachments");
        fs::create_dir_all(&primary).unwrap();
        fs::set_permissions(&primary, fs::Permissions::from_mode(0o755)).unwrap();
        let month = month_dir_in(&primary, &d.0.join("fallback")).unwrap();
        assert_eq!((mode(&primary), mode(&month)), (0o700, 0o700));
        let src = d.0.join("src.txt");
        fs::write(&src, b"x").unwrap();
        fs::set_permissions(&src, fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(mode(&copy_all_into(&month, &[src]).unwrap()[0]), 0o600);
        assert_eq!(mode(&save_named_bytes_in(&month, "up.txt", b"x").unwrap()), 0o600);
        assert_eq!(mode(&save_bytes_in(&month, "png", b"x").unwrap()), 0o600);
        // The sibling can't be used and the fallback is a link (someone else's planted one).
        fs::write(d.0.join("blocked"), b"").unwrap();
        let elsewhere = d.0.join("elsewhere");
        fs::create_dir_all(&elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, d.0.join("linked-fallback")).unwrap();
        assert!(month_dir_in(&d.0.join("blocked"), &d.0.join("linked-fallback")).is_err());
        assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 0);
        // A fallback made fresh is private too.
        let fresh = month_dir_in(&d.0.join("blocked"), &d.0.join("fallback")).unwrap();
        assert_eq!((mode(&d.0.join("fallback")), mode(&fresh)), (0o700, 0o700));
    }

    /// Review 460, 5 and 7: characters that show as nothing go; long names stay within 80
    /// characters and 215 bytes, extension kept.
    #[test]
    fn names_lose_every_hidden_character_and_fit_255_bytes() {
        for c in [
            '\u{2028}',
            '\u{2029}',
            '\u{061C}',
            '\u{180E}',
            '\u{E0041}',
            '\u{200B}',
            '\u{202E}',
            '\u{2066}',
            '\u{FEFF}',
            '\u{00AD}',
            '\u{2063}',
        ] {
            assert_eq!(sanitize_name(&format!("a{c}b.txt")), "ab.txt", "U+{:04X}", c as u32);
        }
        let korean = format!("{}.pdf", "가".repeat(79));
        let cleaned = sanitize_name(&korean);
        assert!(cleaned.len() <= NAME_BYTES && cleaned.chars().count() <= NAME_CHARS, "{}", cleaned.len());
        assert!(cleaned.ends_with("가.pdf"));
        assert_eq!(cleaned.chars().count(), 70 + 4, "215 bytes: 70 three-byte characters and `.pdf`");
        let emoji = format!("{}.txt", "😀".repeat(70));
        assert!(sanitize_name(&emoji).len() <= NAME_BYTES);
        // Whole: `{ms}-{n}-` and the name within 255 bytes.
        let d = TempDir::new();
        let path = save_named_bytes_in(&d.0, &korean, b"x").unwrap();
        assert!(path.file_name().unwrap().len() <= 255);
    }

    #[test]
    fn uploaded_bytes_keep_the_name_rules() {
        let d = TempDir::new();
        let path = save_named_bytes_in(&d.0, "a/b.txt", b"hi").unwrap();
        assert!(path.file_name().unwrap().to_string_lossy().ends_with("-a_b.txt"));
        let path = save_named_bytes_in(&d.0, "", b"").unwrap();
        assert!(path.file_name().unwrap().to_string_lossy().ends_with("-file"));
        assert!(save_named_bytes("x", &vec![0u8; MAX_FILE_BYTES as usize + 1]).is_err());
    }

    /// The app puts files there too: one of the same name stays as it is.
    #[test]
    fn an_upload_is_not_written_over_a_file_that_is_there() {
        let d = TempDir::new();
        let (own, shared) = (d.0.join("own"), d.0.join("shared"));
        let upload = |id: &str| {
            let (root, path) = new_upload(&own, &shared, id).unwrap();
            fs::write(&path, id).unwrap();
            (root, path)
        };
        // All in the same millisecond.
        let (root, path) = upload("1");
        let first = send_upload_at(&root, &path, "a.txt", 1, 7).unwrap();
        assert_eq!(first.file_name().unwrap(), "7-0-a.txt");
        let month = first.parent().unwrap();
        fs::write(month.join("7-1-a.txt"), "the app's").unwrap();
        let (root, path) = upload("2");
        let second = send_upload_at(&root, &path, "a.txt", 1, 7).unwrap();
        assert_eq!(second.file_name().unwrap(), "7-2-a.txt");
        for (name, text) in [("7-0-a.txt", "1"), ("7-1-a.txt", "the app's"), ("7-2-a.txt", "2")] {
            assert_eq!(fs::read_to_string(month.join(name)).unwrap(), text);
        }
        // What is gone, or lost a part, isn't taken for the file, and leaves no name behind.
        let count = || fs::read_dir(month).unwrap().count();
        let (root, path) = upload("3");
        assert_eq!(send_upload(&root, &path, "b.txt", 2).unwrap_err().kind(), std::io::ErrorKind::NotFound);
        assert_eq!(count(), 3);
        send_upload(&root, &path, "b.txt", 1).unwrap();
        assert_eq!(send_upload(&root, &path, "b.txt", 1).unwrap_err().kind(), std::io::ErrorKind::NotFound);
        assert_eq!(count(), 4);
    }
}
