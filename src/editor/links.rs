//! Web destinations and byte ranges shared by the message parser and link actions.

use std::ops::Range;

use url::{Host, Url};

pub(super) const MAX_LINKS: usize = 500;
const MAX_WEB_URL_BYTES: usize = 2048;
const MAX_BARE_SCAN_BYTES: usize = MAX_WEB_URL_BYTES + 4;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WebLink {
    pub range: Range<usize>,
    pub url: String,
    pub host_note: Option<String>,
}

pub(super) fn check_web_url(raw: &str) -> Option<String> {
    if raw.len() > MAX_WEB_URL_BYTES || raw.chars().any(|ch| ch.is_whitespace() || ch.is_control() || ch == '\\') {
        return None;
    }
    let prefix = web_prefix_len(raw)?;
    let parsed = Url::parse(raw).ok()?;
    let authority = raw[prefix..].split(['/', '?', '#']).next()?;
    if parsed.host().is_none()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || authority.contains('@')
    {
        return None;
    }
    Some(parsed.into())
}

fn web_prefix_len(text: &str) -> Option<usize> {
    if text.get(..8).is_some_and(|s| s.eq_ignore_ascii_case("https://")) {
        Some(8)
    } else if text.get(..7).is_some_and(|s| s.eq_ignore_ascii_case("http://")) {
        Some(7)
    } else {
        None
    }
}

fn is_hangul(ch: char) -> bool {
    matches!(ch, '\u{1100}'..='\u{11ff}' | '\u{3130}'..='\u{318f}' | '\u{a960}'..='\u{a97f}' | '\u{ac00}'..='\u{d7ff}')
}

fn is_particle(word: &str) -> bool {
    matches!(
        word,
        "을" | "를"
            | "이"
            | "가"
            | "은"
            | "는"
            | "에"
            | "의"
            | "로"
            | "와"
            | "과"
            | "도"
            | "만"
            | "으로"
            | "에서"
            | "에게"
            | "부터"
            | "까지"
            | "이나"
            | "나"
            | "라고"
            | "이라고"
            | "입니다"
            | "이에요"
            | "예요"
            | "이다"
            | "처럼"
            | "보다"
            | "에서는"
            | "에서도"
            | "에는"
            | "에도"
            | "으로는"
            | "로는"
            | "까지는"
            | "이고"
            | "이며"
            | "인데"
            | "이라는"
            | "라는"
    )
}

fn path_boundary(ch: char) -> bool {
    matches!(ch, '/' | '=' | '?' | '#' | '&' | '-' | '_')
}

fn bare_url_at(text: &str, allow_trailing: bool) -> Option<(usize, String)> {
    let prefix = web_prefix_len(text)?;
    let mut end = prefix;
    let mut in_path = false;
    let mut previous = '/';
    let bytes = text.as_bytes();
    while end < text.len() {
        // Bound rejected tokens too: another scheme inside them may be scanned next.
        if end > MAX_BARE_SCAN_BYTES {
            return None;
        }
        let byte = bytes[end];
        if byte.is_ascii_alphanumeric()
            || matches!(
                byte,
                b'-' | b'.'
                    | b'_'
                    | b'~'
                    | b':'
                    | b'/'
                    | b'?'
                    | b'#'
                    | b'['
                    | b']'
                    | b'@'
                    | b'!'
                    | b'$'
                    | b'&'
                    | b'\''
                    | b'('
                    | b')'
                    | b'*'
                    | b'+'
                    | b','
                    | b';'
                    | b'='
                    | b'%'
            )
        {
            in_path |= matches!(byte, b'/' | b'?' | b'#');
            previous = char::from(byte);
            end += 1;
            continue;
        }
        let rest = &text[end..];
        let ch = rest.chars().next()?;
        if rest.starts_with("\\_") {
            previous = '_';
            end += 2;
        } else if !ch.is_ascii() && ch.is_alphanumeric() && in_path && path_boundary(previous) {
            let mut word_end = 0;
            for (offset, ch) in rest.char_indices() {
                if !ch.is_alphanumeric() {
                    break;
                }
                word_end = offset + ch.len_utf8();
                if end + word_end > MAX_BARE_SCAN_BYTES {
                    return None;
                }
            }
            let word = &rest[..word_end];
            if is_particle(word) {
                break;
            }
            previous = word.chars().next_back()?;
            end += word_end;
        } else {
            break;
        }
    }
    if end > MAX_BARE_SCAN_BYTES || (!allow_trailing && end == text.len()) {
        return None;
    }
    let stopped = text[end..].chars().next();
    if stopped.is_some_and(|ch| {
        matches!(ch, '…' | '{' | '}')
            || (ch == '<' && path_boundary(previous))
            || (!ch.is_ascii() && ch.is_alphanumeric() && !is_hangul(ch))
    }) {
        return None;
    }
    let cut_host = !in_path && stopped.is_some_and(is_hangul);
    if cut_host && text[..end].ends_with('.') {
        return None;
    }
    let mut opens = [0usize; 2];
    let mut closes = [0usize; 2];
    for byte in text[..end].bytes() {
        match byte {
            b'(' => opens[0] += 1,
            b')' => closes[0] += 1,
            b'[' => opens[1] += 1,
            b']' => closes[1] += 1,
            _ => {}
        }
    }
    while end > prefix {
        let candidate = &text[..end];
        if candidate.ends_with("...") {
            return None;
        }
        match text.as_bytes()[end - 1] {
            b'.' | b',' | b';' | b':' | b'!' | b'?' | b'\'' | b'*' => end -= 1,
            b'(' => {
                opens[0] -= 1;
                end -= 1;
            }
            b'[' => {
                opens[1] -= 1;
                end -= 1;
            }
            b')' if closes[0] > opens[0] => {
                closes[0] -= 1;
                end -= 1;
            }
            b']' if closes[1] > opens[1] => {
                closes[1] -= 1;
                end -= 1;
            }
            _ => break,
        }
    }
    if end <= prefix {
        return None;
    }
    let raw = text[..end].replace("\\_", "_");
    let url = check_web_url(&raw)?;
    if cut_host {
        let parsed = Url::parse(&url).ok()?;
        let host = parsed.host_str()?;
        if !host.contains('.') && host != "localhost" {
            return None;
        }
    }
    Some((end, url))
}

pub(super) fn find_bare_web_urls(input: &str, allow_trailing: bool) -> Vec<WebLink> {
    let mut found = Vec::new();
    let mut offset = 0;
    let mut previous: Option<char> = None;
    while offset < input.len() && found.len() < MAX_LINKS {
        let rest = &input[offset..];
        if !previous.is_some_and(|ch| ch.is_ascii_alphanumeric())
            && let Some((len, url)) = bare_url_at(rest, allow_trailing)
        {
            let end = offset + len;
            found.push(WebLink { range: offset..end, url, host_note: None });
            previous = input[..end].chars().next_back();
            offset = end;
        } else {
            let ch = rest.chars().next().unwrap();
            previous = Some(ch);
            offset += ch.len_utf8();
        }
    }
    found
}

pub(super) fn clean_link_text(text: &str) -> String {
    text.chars()
        .filter(|ch| {
            !matches!(ch,
                '\u{0000}'..='\u{001f}' | '\u{007f}'..='\u{009f}' | '\u{061c}' | '\u{200b}' |
                '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}' |
                '\u{2066}'..='\u{2069}' | '\u{feff}'
            )
        })
        .collect()
}

pub(super) fn host_note(link_text: &str, actual_url: &str) -> Option<String> {
    let parsed = Url::parse(actual_url).ok()?;
    let actual = parsed.host_str()?;
    let actual_cmp = actual.strip_prefix("www.").unwrap_or(actual).trim_end_matches('.');
    let cleaned = clean_link_text(link_text).replace(['\u{3002}', '\u{ff0e}'], ".");
    for word in cleaned.split(|ch: char| !ch.is_ascii_alphanumeric() && !"-._/:@%".contains(ch)) {
        let lower = word.to_ascii_lowercase();
        let prefix = web_prefix_len(&lower);
        let authority = lower[prefix.unwrap_or(0)..].split('/').next().unwrap_or_default();
        let host = authority
            .rsplit('@')
            .next()
            .unwrap_or_default()
            .split(':')
            .next()
            .unwrap_or_default()
            .trim_end_matches('.');
        let known_suffix = host.rsplit_once('.').is_some_and(|(name, suffix)| {
            !name.is_empty()
                && matches!(
                    suffix,
                    "com" | "net" | "org" | "io" | "dev" | "ai" | "app" | "co" | "kr" | "jp" | "gov" | "edu"
                )
        });
        if prefix.is_none() && !lower.starts_with("www.") && !known_suffix {
            continue;
        }
        let shown = Url::parse(&format!("https://{host}")).ok();
        let shown = shown.as_ref().and_then(Url::host_str).map(|h| h.strip_prefix("www.").unwrap_or(h));
        if shown.is_none_or(|host| {
            actual_cmp != host && !actual_cmp.strip_suffix(host).is_some_and(|prefix| prefix.ends_with('.'))
        }) {
            return Some(format!("({})", clean_link_text(actual)));
        }
    }
    None
}

pub(super) fn is_local_address(url: &str) -> bool {
    let Ok(parsed) = Url::parse(url) else { return false };
    match parsed.host() {
        Some(Host::Domain(host)) => {
            let host = host.trim_end_matches('.');
            host == "localhost" || host.ends_with(".localhost")
        }
        Some(Host::Ipv4(ip)) => ip.octets()[0] == 127 || ip.is_unspecified(),
        Some(Host::Ipv6(ip)) => {
            ip.is_loopback() || ip.to_ipv4_mapped().is_some_and(|ip| ip.octets()[0] == 127 || ip.is_unspecified())
        }
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn web_url_validation_uses_only_http_and_https_without_credentials() {
        for raw in [
            "javascript:alert(1)",
            "file:///tmp/a",
            "mailto:a@b.com",
            "//a.com",
            "https://",
            "https://github.com@evil.com",
            "https://토큰@github.com/",
            "https://user:pass@a.com",
            "https://@a.com",
            "https://a.com/a b",
            "https://a.com/\t",
            "https://a.com/\n",
            "https://a.com/\u{85}",
            "https://a.com/\u{a0}",
            r"https://a.com\b",
            "https://[broken/",
        ] {
            assert_eq!(check_web_url(raw), None, "{raw:?}");
        }
        let at_limit = format!("https://a.com/{}", "a".repeat(2048 - "https://a.com/".len()));
        assert!(check_web_url(&at_limit).is_some());
        assert!(check_web_url(&format!("{at_limit}a")).is_none());
        assert_eq!(check_web_url("HTTPS://A.com/B"), Some("https://a.com/B".into()));
        assert_eq!(check_web_url("http://0x7f000001/"), Some("http://127.0.0.1/".into()));
        assert_eq!(
            check_web_url("https://한글.kr/한국어\u{202e}"),
            Some("https://xn--bj0bj06e.kr/%ED%95%9C%EA%B5%AD%EC%96%B4%E2%80%AE".into())
        );
    }

    #[test]
    fn bare_addresses_follow_the_entire_specification_table() {
        for (text, expected) in [
            ("https://a.com/b.", Some("https://a.com/b")),
            ("(https://a.com/b)", Some("https://a.com/b")),
            ("https://en.wikipedia.org/wiki/Rust_(language)", Some("https://en.wikipedia.org/wiki/Rust_(language)")),
            ("https://a.com/b를 보세요", Some("https://a.com/b")),
            ("https://a.com에서", Some("https://a.com/")),
            ("https://github.com/o/r/pull/12입니다.", Some("https://github.com/o/r/pull/12")),
            (
                "https://ko.wikipedia.org/wiki/한국어_위키백과",
                Some("https://ko.wikipedia.org/wiki/%ED%95%9C%EA%B5%AD%EC%96%B4_%EC%9C%84%ED%82%A4%EB%B0%B1%EA%B3%BC"),
            ),
            ("https://a.com/wiki/도로", Some("https://a.com/wiki/%EB%8F%84%EB%A1%9C")),
            ("https://a.com/를", Some("https://a.com/")),
            ("https://a.com/a_b__c__d", Some("https://a.com/a_b__c__d")),
            (r"https://a.com/a\_b", Some("https://a.com/a_b")),
            ("https://github.com/o/r/pull/12(머지됨)", Some("https://github.com/o/r/pull/12")),
            ("https://a.com/b/에서는", Some("https://a.com/b/")),
            ("https://a.com/{id}", None),
            ("https://a.com/${id}", None),
            ("https://a.com/<id>", None),
            ("https://a.com<br>", Some("https://a.com/")),
            ("https://www.gіthub.com", None),
            ("https://a.com/café/menu", None),
            ("http://서버:3000/", None),
            ("https://한글.kr", None),
            ("https://a.한국", None),
            ("https://a.com.한국", None),
            ("https://a.com/very-lo…", None),
            ("https://a.com/very-lo...", None),
            ("https://", None),
            ("\"https://a.com/b\"", Some("https://a.com/b")),
            ("HTTPS://A.com/B", Some("https://a.com/B")),
            ("xhttps://a.com", None),
            ("3https://a.com", None),
            ("주소는https://a.com", Some("https://a.com/")),
            ("http://localhost에서", Some("http://localhost/")),
            ("https://a.com/b.,;:!?'*", Some("https://a.com/b")),
            ("https://a.com/b...)", None),
            ("https://a.com/compare/a...b", Some("https://a.com/compare/a...b")),
            ("https://a.com/b]", Some("https://a.com/b")),
            ("https://a.com/b[", Some("https://a.com/b")),
        ] {
            let links = find_bare_web_urls(text, true);
            let actual: Vec<_> = links.iter().map(|link| link.url.as_str()).collect();
            assert_eq!(actual, expected.into_iter().collect::<Vec<_>>(), "{text:?}");
            for link in links {
                assert!(text.is_char_boundary(link.range.start) && text.is_char_boundary(link.range.end));
            }
        }
    }

    #[test]
    fn bare_address_ranges_limits_and_drafts_are_explicit() {
        let text = "앞 https://a.com/b. 뒤 HTTPS://B.com/C";
        let links = find_bare_web_urls(text, true);
        assert_eq!(&text[links[0].range.clone()], "https://a.com/b");
        assert_eq!(&text[links[1].range.clone()], "HTTPS://B.com/C");
        assert_eq!(links[1].url, "https://b.com/C");
        assert_eq!(find_bare_web_urls(&"https://a.com/ ".repeat(501), true).len(), 500);
        assert!(find_bare_web_urls("https://a.com/b", false).is_empty());
        assert_eq!(find_bare_web_urls("https://a.com/b ", false).len(), 1);
        assert_eq!(find_bare_web_urls("https://a.com/b\n", false).len(), 1);
    }

    #[test]
    fn draft_addresses_wait_before_trimming_trailing_punctuation() {
        for (raw, completed) in [
            ("https://github.", "https://github/"),
            ("https://www.", "https://www/"),
            ("https://github.com/foo.", "https://github.com/foo"),
            ("https://a.com/b.", "https://a.com/b"),
        ] {
            assert!(find_bare_web_urls(raw, false).is_empty(), "{raw}");
            assert_eq!(find_bare_web_urls(raw, true)[0].url, completed);
            for suffix in [" ", "\n"] {
                assert_eq!(find_bare_web_urls(&format!("{raw}{suffix}"), false)[0].url, completed);
            }
        }
    }

    #[test]
    fn repeated_scheme_candidates_finish_with_bounded_work() {
        let input = "https://".repeat(40_000);
        let start = std::time::Instant::now();
        let links = find_bare_web_urls(&input, true);
        let elapsed = start.elapsed();
        println!("320KB repeated schemes: {elapsed:?}");
        assert!(elapsed < std::time::Duration::from_secs(5), "{elapsed:?}");
        assert!(links.len() <= MAX_LINKS);
    }

    #[test]
    fn host_notes_follow_the_entire_specification_table() {
        for (label, actual, note) in [
            ("github.com", "https://evil.com/", true),
            ("github.com:443", "https://evil.com/", true),
            ("https://github.com/login", "https://evil.com/", true),
            ("github.com (github.com)", "https://evil.com/", true),
            ("→ github.com", "https://evil.com/", true),
            ("github.com 로그인", "https://evil.com/", true),
            ("gіthub.com", "https://evil.com/", true),
            ("git\u{200b}hub.com", "https://evil.com/", true),
            ("github.com", "https://docs.github.com/", false),
            ("README.md", "https://github.com/", false),
            ("src/main.rs 보기", "https://github.com/", false),
            ("여기", "https://evil.com/", false),
            ("WWW.GITHUB.COM", "https://github.com/", false),
            ("github.com", "https://www.github.com/", false),
            ("docs.github.com", "https://github.com/", true),
            ("github.com → evil.com", "https://github.com/", true),
            ("https://", "https://evil.com/", true),
            ("example.me", "https://evil.com/", false),
        ] {
            assert_eq!(host_note(label, actual).is_some(), note, "{label:?} -> {actual}");
        }
        assert_eq!(host_note("github.com", "https://evil.com/"), Some("(evil.com)".into()));
    }

    #[test]
    fn host_notes_normalize_sentence_and_unicode_dots() {
        for label in [
            "github.com.",
            "github。com",
            "github．com",
            "github。com。",
            "github.com.:443",
            "https://github。com/login",
        ] {
            assert_eq!(host_note(label, "https://evil.com/"), Some("(evil.com)".into()), "{label}");
            assert_eq!(host_note(label, "https://github.com/"), None, "{label}");
        }
    }

    #[test]
    fn link_labels_remove_only_the_drawing_spec_control_list() {
        let forbidden =
            [0, 0x1f, 0x7f, 0x9f, 0x61c, 0x200b, 0x200e, 0x200f, 0x2028, 0x202e, 0x2060, 0x2066, 0x2069, 0xfeff];
        for code in forbidden {
            assert_eq!(clean_link_text(&format!("a{}b", char::from_u32(code).unwrap())), "ab");
        }
        assert_eq!(clean_link_text("👨\u{200d}👩 한글"), "👨\u{200d}👩 한글");
    }

    #[test]
    fn local_addresses_include_normalized_loopback_hosts() {
        for address in [
            "http://localhost:3000",
            "https://app.localhost",
            "http://127.2.3.4",
            "http://0.0.0.0",
            "http://[::1]:3000",
            "http://0x7f000001",
        ] {
            assert!(is_local_address(address), "{address}");
        }
        for address in
            ["https://localhost.evil.com", "http://128.0.0.1", "http://[::2]", "https://example.com", "broken"]
        {
            assert!(!is_local_address(address), "{address}");
        }
    }

    #[test]
    fn local_addresses_include_final_dots_and_mapped_ipv4_loopback() {
        for address in [
            "http://localhost.:3000/",
            "https://app.localhost./",
            "http://[::ffff:127.0.0.1]/",
            "http://[::ffff:127.2.3.4]/",
        ] {
            assert!(is_local_address(address), "{address}");
        }
        for address in ["http://localhost.evil.com./", "http://[::ffff:128.0.0.1]/"] {
            assert!(!is_local_address(address), "{address}");
        }
    }
}
