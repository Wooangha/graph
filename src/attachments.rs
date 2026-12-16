//! Storage and message formatting for local chat image attachments.

use std::collections::HashSet;
use std::fs;
use std::fs::OpenOptions;
use std::io::Write;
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

/// Persistent clipboard storage, with a temporary-directory fallback.
pub fn attachments_dir() -> PathBuf {
    #[cfg(test)]
    {
        crate::store::test_store_root().join("attachments")
    }
    #[cfg(not(test))]
    {
        std::env::var_os("APPDATA")
            .filter(|value| !value.is_empty())
            .map(|root| PathBuf::from(root).join("ai-graph").join("attachments"))
            .unwrap_or_else(|| std::env::temp_dir().join("ai-graph-attachments"))
    }
}

/// Save image bytes under a fresh name without replacing any existing file.
pub fn save_bytes_in(dir: &Path, ext: &str, bytes: &[u8]) -> anyhow::Result<PathBuf> {
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);

    let ext = ext.strip_prefix('.').unwrap_or(ext).to_ascii_lowercase();
    if !["png", "jpg", "jpeg", "webp", "gif", "bmp"].contains(&ext.as_str()) {
        bail!("unsupported image extension: {ext}");
    }
    fs::create_dir_all(dir)
        .with_context(|| format!("failed to create image attachment directory {}", dir.display()))?;
    let timestamp =
        SystemTime::now().duration_since(UNIX_EPOCH).context("system clock is before the Unix epoch")?.as_millis();
    loop {
        let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let path = dir.join(format!("paste-{timestamp}-{sequence}.{ext}"));
        let mut file = match OpenOptions::new().write(true).create_new(true).open(&path) {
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
    save_bytes_in(&attachments_dir(), ext, bytes)
}

/// Append Markdown images using escaped labels and percent-encoded file URLs.
#[cfg(any(feature = "gui", test))]
pub fn compose_message_with_images(text: &str, images: &[PathBuf]) -> String {
    if images.is_empty() {
        return text.to_owned();
    }
    let mut message = text.trim_end().to_owned();
    if !message.is_empty() {
        message.push_str("\n\n");
    }
    for (index, path) in images.iter().enumerate() {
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
        message.push_str(&format!("![{label}](<{url}>)"));
    }
    message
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
}
