//! Short names for requests, and the first line of a longer text (docs/phone-screens-spec.md 2.1,
//! 2.2). Pure. All of it runs under the runtime's lock and on whatever an agent or the user
//! wrote, so a text is cut before it is looked at.

use crate::drawing::{fence, figure};
use crate::inbox::{plain_text, shorten, view::line_glance};
use crate::model::Graph;

use super::{Party, Request};

/// The longest title, in characters.
pub const TITLE_CHARS: usize = 40;
/// How much of one line is cleaned, and how much of a text is looked at for it.
const LINE_SEEN: usize = 400;
const TEXT_SEEN: usize = 4000;
/// How many sentences a title is chosen from.
const SENTENCES: usize = 4;

/// The first `max` characters of `text`.
pub fn head(text: &str, max: usize) -> &str {
    text.char_indices().nth(max).map_or(text, |(end, _)| &text[..end])
}

/// The first line of `text` that has something on it, without the marks of its markdown, in at
/// most `max` characters. A code block is `코드`, and a drawing `그림`.
pub fn first_line(text: &str, max: usize) -> Option<String> {
    let lines: Vec<&str> = head(text, TEXT_SEEN).lines().collect();
    (0..lines.len()).find_map(|at| {
        if let Some(code) = fence::block(&lines, at, false) {
            let drawing = figure::Lang::of(code.lang, code.item.is_some()).is_some();
            return Some(if drawing { "그림" } else { "코드" }.to_string());
        }
        line_glance(head(lines[at], LINE_SEEN)).map(|line| shorten(&line, max))
    })
}

/// The title an agent gave its request with `send_message` or `post_group`; `None`: nothing in it
/// can be seen.
pub fn given_title(text: &str) -> Option<String> {
    let line = plain_text(head(text.trim_start(), LINE_SEEN)).split_whitespace().collect::<Vec<_>>().join(" ");
    line_glance(&line).and_then(|line| seen(shorten(&line, TITLE_CHARS)))
}

/// `title`, unless all of it is blank. `plain_text` leaves these: they have a place on a line, but
/// no look.
fn seen(title: String) -> Option<String> {
    const BLANK: [char; 6] = ['\u{3164}', '\u{115F}', '\u{1160}', '\u{FFA0}', '\u{2800}', '\u{00AD}'];
    let blank = title.chars().all(|c| c.is_whitespace() || BLANK.contains(&c));
    (!blank).then_some(title)
}

/// The title of `r` (2.1, 2.2). Once chosen it is kept with the request. A question's is its first
/// line.
pub fn title_of<'a>(graph: &Graph, r: &'a Request) -> Option<&'a str> {
    if let (Some(title), Party::Node(_)) = (&r.title, r.from) {
        return Some(title);
    }
    let choose = || match &r.ask {
        Some(ask) => first_line(&ask.question, TITLE_CHARS).and_then(seen),
        None => request_title(&r.content, r.from, graph.node(r.to).map_or("", |n| n.name.as_str())),
    };
    r.kept.title.get_or_init(choose).as_deref()
}

/// The first line of the answer to `r`, which is closed: 80 characters. Kept with the request.
pub fn first_of_reply(r: &Request) -> Option<&str> {
    let reply = r.reply.as_deref()?;
    r.kept.first.get_or_init(|| first_line(reply, REPLY_CHARS)).as_deref()
}

/// The first line of an answer in the list of the latest answers.
pub const REPLY_CHARS: usize = 80;

/// What a request without a title of its own is called, by its text (2.2). `to`: the name of the
/// agent it went to.
pub fn request_title(text: &str, from: Party, to: &str) -> Option<String> {
    let title = if from == Party::User { user_title(text) } else { agent_title(head(text, TEXT_SEEN), to) };
    title.and_then(seen)
}

// ───── the user's requests ─────

fn user_title(text: &str) -> Option<String> {
    // Whole lines, so that no link is cut in two: how long one line is doesn't matter to `lines`.
    let mut looked = 0;
    let mut said = String::new();
    for line in text.lines() {
        if looked >= TEXT_SEEN {
            break;
        }
        let line = head(line, TEXT_SEEN);
        looked += line.chars().count() + 1;
        said.push_str(&without_files(line).0);
        said.push('\n');
    }
    first_line(&said, TITLE_CHARS).or_else(|| {
        // They stand at the end, a line for each, and here before anything else.
        let lines = text.lines().take(100).map(|line| without_files(head(line, TEXT_SEEN)).1);
        let files: usize = lines.sum();
        (files > 0).then(|| format!("첨부 {files}개"))
    })
}

/// `line` without the pictures and the attachments in it, and how many there were. Attachments are
/// links to the copies this app made (attachments spec 5b); other links are the user's words.
fn without_files(line: &str) -> (String, usize) {
    let (mut out, mut files, mut rest) = (String::new(), 0, line);
    while let Some(at) = rest.find('[') {
        let picture = rest[..at].ends_with('!');
        match link(&rest[at..]).filter(|(_, address)| picture || is_copy(address)) {
            Some((len, _)) => {
                out.push_str(&rest[..at - usize::from(picture)]);
                files += 1;
                rest = &rest[at + len..];
            }
            None => {
                out.push_str(&rest[..=at]);
                rest = &rest[at + 1..];
            }
        }
    }
    out.push_str(rest);
    (out, files)
}

/// `[text](address)` or `[text](<address>)` at the start of `s`: how long it is, and its address.
/// The text has no brackets of its own, but escaped ones.
fn link(s: &str) -> Option<(usize, &str)> {
    let mut escaped = false;
    let end = s[1..].find(|c| {
        let found = !escaped && matches!(c, '[' | ']');
        escaped = !escaped && c == '\\';
        found
    })? + 1;
    let after = s[end..].strip_prefix("](")?;
    let (address, close) = match after.strip_prefix('<') {
        Some(inner) => (&inner[..inner.find(">)")?], 3),
        None => (&after[..after.find(')')?], 1),
    };
    Some((end + 2 + address.len() + close, address))
}

/// `file://…-attachments/YYYY-MM/<file>`.
fn is_copy(address: &str) -> bool {
    let Some(path) = address.strip_prefix("file://") else { return false };
    let mut parts = path.rsplit('/');
    let (Some(name), Some(month), Some(folder)) = (parts.next(), parts.next(), parts.next()) else { return false };
    let is_month =
        month.len() == 7 && month.char_indices().all(|(at, c)| if at == 4 { c == '-' } else { c.is_ascii_digit() });
    !name.is_empty() && is_month && folder.ends_with("-attachments")
}

// ───── the agents' requests ─────

/// Headings that say there is something to do, but not what.
const WANTED: &[&str] = &[
    "목표",
    "부탁",
    "부탁드릴일",
    "부탁드릴것",
    "부탁할일",
    "부탁할것",
    "요청",
    "요청사항",
    "할일",
    "해주실것",
    "해야할일",
    "맡길일",
    "이번에할일",
    "이번에받고싶은것",
    "질문",
    "goal",
    "goals",
    "task",
    "tasks",
    "request",
    "requests",
    "ask",
    "asks",
    "whattodo",
    "todo",
    "objective",
];
/// How headings of what stands around it start.
const AROUND: &[&str] = &[
    "배경",
    "상황",
    "작업 장소",
    "작업 폴더",
    "작업 위치",
    "참고",
    "맥락",
    "지금",
    "전제",
    "지킬 것",
    "제약",
    "규칙",
    "답에",
    "보고",
    "background",
    "context",
    "note",
    "constraint",
];
/// The ends of `결제 화면 검토: …`: a kind of work, before a colon.
const KINDS: &[&str] =
    &["요청", "부탁", "단위", "작업", "일", "수정", "확인", "보기", "검토", "리뷰", "review", "task"];
const HELLO: &[&str] = &[
    "안녕",
    "수고",
    "고맙",
    "감사",
    "좋습니다",
    "좋아요",
    "좋네요",
    "좋았",
    "잘 봤",
    "잘 받",
    "잘 했",
    "알겠",
    "확인했",
];
const HELLO_EN: &[&str] = &["hi", "hello", "hey", "thanks", "thank", "great", "ok", "okay"];
const PLEASE: &[&str] = &[
    "주세요",
    "주십시오",
    "주십쇼",
    "주시기 바랍니다",
    "부탁해요",
    "부탁합니다",
    "부탁드려요",
    "부탁드립니다",
    "바랍니다",
    "바라요",
    "맡깁니다",
    "맡겨요",
    "해줘",
    "해라",
];
const QUESTION: &[&str] = &["할까요", "나요", "인가요", "습니까"];
const PLEASE_EN: &[&str] = &[
    "please",
    "review",
    "fix",
    "check",
    "write",
    "add",
    "make",
    "find",
    "run",
    "implement",
    "look",
    "compare",
    "test",
    "update",
    "investigate",
    "summarize",
    "summarise",
];
/// Ends of words about work that came before.
const THANKS: &[&str] = &[
    "고마워요",
    "고맙습니다",
    "감사합니다",
    "받았어요",
    "받았습니다",
    "봤어요",
    "봤습니다",
    "넣었어요",
    "넣었습니다",
    "넣어요",
    "올렸어요",
    "올렸습니다",
    "통과했어요",
    "통과했습니다",
    "좋았어요",
    "thanks",
    "thank you",
];
/// How to answer, or what not to do: that doesn't say what it is about.
const RULES: &[&str] = &[
    "마세요",
    "말아 주세요",
    "말고",
    "하지 않",
    "금지",
    "불통과",
    "한 번에",
    "한 번만",
    "읽기만",
    "답은 ",
    "답에 ",
    "답만 ",
];

struct Line {
    heading: bool,
    item: bool,
    /// The heading it stands under, or the label before its colon.
    under: String,
    text: String,
}

fn agent_title(text: &str, to: &str) -> Option<String> {
    let lines = lines_of(text, to);
    let said = named_by_its_first_line(&lines).or_else(|| {
        let plain = |l: &&Line| !l.heading;
        let wanted = |l: &&Line| plain(l) && is_wanted(&l.under);
        let body = |l: &&Line| plain(l) && !is_around(&l.under);
        let heading = || lines.iter().find(|l| l.heading && !says_nothing(&l.text)).map(|l| l.text.clone());
        best(lines.iter().filter(wanted).filter(|l| !l.item))
            .or_else(|| best(lines.iter().filter(body).filter(|l| !l.item)))
            .or_else(heading)
            .or_else(|| best(lines.iter().filter(wanted)))
            .or_else(|| best(lines.iter().filter(body)))
            .or_else(|| best(lines.iter().filter(plain)))
    })?;
    let mut title = tidy(&said);
    if title.chars().count() > TITLE_CHARS {
        let bare = without_brackets(&title, |_| true);
        if !bare.trim().is_empty() {
            title = bare.trim().to_string();
        }
    }
    (!title.is_empty()).then(|| shorten(&title, TITLE_CHARS))
}

/// The lines that can say something, without their marks: no code, tables, quotes, rules or HTML.
fn lines_of(text: &str, to: &str) -> Vec<Line> {
    let raw: Vec<&str> = text.lines().collect();
    let (mut out, mut under, mut at) = (Vec::new(), String::new(), 0);
    while at < raw.len() {
        if let Some(code) = fence::block(&raw, at, false) {
            at = code.next;
            continue;
        }
        let line = head(raw[at].trim(), LINE_SEEN);
        at += 1;
        let tag = line.strip_prefix('<').map(|l| l.strip_prefix('/').unwrap_or(l));
        if line.starts_with(['|', '>']) || tag.is_some_and(|l| l.starts_with(|c: char| c.is_ascii_alphabetic())) {
            continue;
        }
        let bold = line.strip_suffix(':').unwrap_or(line).strip_prefix("**").and_then(|l| l.strip_suffix("**"));
        let heading = is_heading(line) || bold.is_some_and(|l| !l.is_empty() && !l.contains('*'));
        let (item, line) = match numbered(line) {
            Some(rest) => (true, rest),
            None => (["- ", "* ", "+ ", "• "].iter().any(|mark| line.starts_with(mark)), line),
        };
        let Some(plain) = line_glance(line) else { continue };
        let plain = plain.strip_prefix("• ").unwrap_or(&plain);
        if heading {
            // `**부탁**:` keeps its colon.
            under = plain.trim_end_matches([':', '：']).trim().to_string();
            out.push(Line { heading: true, item: false, under: under.clone(), text: under.clone() });
            continue;
        }
        let plain = without_name(plain, to);
        let labelled = plain.split_once([':', '：']).filter(|(label, rest)| {
            let label = label.trim();
            (1..=12).contains(&label.chars().count())
                && !rest.trim().is_empty()
                && (is_wanted(label) || is_around(label))
                && !is_named_work(plain)
        });
        let (under, text) = labelled.map_or((under.as_str(), plain), |(label, rest)| (label.trim(), rest.trim()));
        if !text.is_empty() {
            out.push(Line { heading: false, item, under: under.into(), text: text.into() });
        }
    }
    out
}

fn is_heading(line: &str) -> bool {
    let hashes = line.bytes().take_while(|b| *b == b'#').count();
    (1..=6).contains(&hashes) && line[hashes..].starts_with(' ')
}

/// The text after `1. ` or `2) `.
fn numbered(line: &str) -> Option<&str> {
    let digits = line.bytes().take_while(u8::is_ascii_digit).count();
    line[digits..].strip_prefix(['.', ')']).filter(|_| digits > 0)?.strip_prefix(' ').map(str::trim_start)
}

/// `line` without the name of whom it speaks to: `qa, …`, `qa님 …`.
fn without_name<'a>(line: &'a str, to: &str) -> &'a str {
    let called = line.get(..to.len()).filter(|name| !to.is_empty() && name.eq_ignore_ascii_case(to));
    let Some(rest) = called.map(|name| &line[name.len()..]) else { return line };
    let after = rest.strip_prefix('님').unwrap_or(rest);
    if after.len() < rest.len() || after.starts_with([',', ':', '.']) {
        after.trim_start_matches([',', ':', '.', ' '])
    } else {
        line
    }
}

fn letters(text: &str) -> usize {
    text.chars().filter(|c| c.is_alphanumeric()).count()
}

/// `목표`, `부탁할 일 (먼저 할 것):`.
fn is_wanted(heading: &str) -> bool {
    let heading = heading.trim().trim_end_matches(['.', ':', '：']);
    let heading = heading.strip_suffix(')').and_then(|h| h.rsplit_once(" (")).map_or(heading, |(h, _)| h);
    let heading: String = heading.to_lowercase().split_whitespace().collect();
    WANTED.contains(&heading.as_str())
}

fn is_around(heading: &str) -> bool {
    let heading = heading.trim().to_lowercase();
    AROUND.iter().any(|start| heading.starts_with(start))
}

/// `구현 단위: 그리기`: within 14 characters what kind of work it is, and then which.
fn is_named_work(line: &str) -> bool {
    let Some((kind, which)) = line.split_once([':', '：']) else { return false };
    let kind = kind.trim_end().to_lowercase();
    let end = KINDS.iter().find(|end| kind.ends_with(*end));
    let short = |end: &&str| kind.chars().count() <= 14 + end.chars().count() && !kind.contains('.');
    end.is_some_and(short) && !which.trim().is_empty()
}

fn says_nothing(line: &str) -> bool {
    !is_named_work(line) && is_wanted(line) || is_around(line) || letters(line) < 5
}

/// The first line, if it is a heading that names the work, or `검토 요청: …`.
fn named_by_its_first_line(lines: &[Line]) -> Option<String> {
    let first = lines.first().filter(|l| (l.heading || !l.item && is_named_work(&l.text)) && !says_nothing(&l.text))?;
    Some(if first.heading { first.text.clone() } else { sentences(&first.text).swap_remove(0) })
}

/// Of the first sentences the one that says best what it is about.
fn best<'a>(lines: impl Iterator<Item = &'a Line>) -> Option<String> {
    let tells = |s: &String| {
        let s = tidy(s);
        letters(&s) >= 5 && has_a_word(&s) && !greets(&s)
    };
    let all: Vec<String> = lines.flat_map(|l| sentences(&l.text)).filter(tells).take(SENTENCES).collect();
    let rule = |s: &&String| RULES.iter().any(|rule| s.contains(rule)) && letters(s) < 28;
    let asks = all.iter().find(|s| asks(s) && !rule(s) && letters(&tidy(s)) >= 12);
    let news = |s: &&String| !rule(s) && !ends_with_any(tidy(s).trim_end_matches(['.', '!']), THANKS);
    asks.or_else(|| all.iter().find(news)).or_else(|| all.iter().find(|s| !rule(s))).or(all.first()).cloned()
}

fn has_a_word(s: &str) -> bool {
    s.chars().zip(s.chars().skip(1)).any(|(a, b)| a.is_alphabetic() && b.is_alphabetic())
}

fn ends_with_any(s: &str, ends: &[&str]) -> bool {
    let s = s.to_lowercase();
    ends.iter().any(|end| s.ends_with(end))
}

fn first_word(s: &str) -> String {
    s.chars().take_while(|c| c.is_ascii_alphabetic()).collect::<String>().to_lowercase()
}

fn greets(s: &str) -> bool {
    let s = ["아주 ", "정말 ", "참 "].iter().find_map(|very| s.strip_prefix(very)).unwrap_or(s);
    HELLO.iter().any(|word| s.starts_with(word))
        || s.strip_prefix('네').is_some_and(|rest| rest.starts_with([',', '.', ' ']))
        || HELLO_EN.contains(&first_word(s).as_str())
}

/// Whether it asks for something: `…해 주세요`, `…할까요?`, `Please …`, `Fix …`.
fn asks(s: &str) -> bool {
    let end = s.trim_end_matches(['.', '!', '?', ')', '"', '\'', '”', '’']);
    let word = first_word(s);
    ends_with_any(end, PLEASE)
        || s[end.len()..].contains('?') && ends_with_any(end, QUESTION)
        || PLEASE_EN.contains(&word.as_str())
        || matches!(word.as_str(), "can" | "could") && s[word.len()..].trim_start().to_lowercase().starts_with("you")
}

/// Not within quotes. At least one.
fn sentences(text: &str) -> Vec<String> {
    let (mut out, mut start, mut quotes) = (Vec::new(), 0, 0);
    let mut ended = false;
    let mut chars = text.char_indices().peekable();
    while let Some((at, c)) = chars.next() {
        if c.is_whitespace() {
            let next = chars.peek().filter(|(_, next)| !next.is_whitespace());
            if ended
                && quotes % 2 == 0
                && let Some((next, _)) = next
            {
                out.push(text[start..at].trim().to_string());
                start = *next;
                ended = false;
            }
            continue;
        }
        quotes += u32::from(matches!(c, '"' | '“' | '”'));
        ended = matches!(c, '.' | '!' | '?' | '。' | '？' | '！' | '…');
    }
    out.push(text[start..].trim().to_string());
    out
}

/// Without what only the reader of the whole needs: hashes, numbers and paths in brackets, folders,
/// the word that joins it to the sentence before, and the full stop.
fn tidy(s: &str) -> String {
    let s = without_brackets(s, is_detail);
    let s = s.trim();
    let join = |word: &&str| {
        s.get(..word.len()).is_some_and(|start| start.eq_ignore_ascii_case(word))
            && s[word.len()..].starts_with([' ', ','])
    };
    let joined = ["그리고", "그럼", "이제", "also", "then", "now"].iter().find(|word| join(word));
    let s = joined.map_or(s, |word| s[word.len()..].trim_start_matches([' ', ',']));
    let s = without_folders(s);
    s.trim_end_matches(['.', ':', '。', ' ']).trim().to_string()
}

/// `s` without the `(…)` whose insides are `out`, with the space before them. Brackets in brackets
/// stay.
fn without_brackets(s: &str, out: impl Fn(&str) -> bool) -> String {
    let mut kept = String::new();
    let mut rest = s;
    while let Some(open) = rest.find(['(', '（']) {
        let inside = open + rest[open..].chars().next().map_or(1, char::len_utf8);
        let end = rest[inside..].find(['(', '（', ')', '）']).map(|end| inside + end);
        let closed = end.filter(|end| rest[*end..].starts_with([')', '）']));
        match closed {
            Some(end) if out(&rest[inside..end]) => {
                kept.push_str(rest[..open].trim_end());
                rest = &rest[end + rest[end..].chars().next().map_or(1, char::len_utf8)..];
            }
            _ => {
                kept.push_str(&rest[..inside]);
                rest = &rest[inside..];
            }
        }
    }
    kept.push_str(rest);
    kept
}

/// A hash, a number of three digits or more, a path or a file's name.
fn is_detail(inside: &str) -> bool {
    let run = |fits: fn(char) -> bool, least: usize| inside.split(|c: char| !fits(c)).any(|run| run.len() >= least);
    let word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let after = |marks: &[char]| inside.match_indices(marks).map(|(at, _)| &inside[at + 1..]).collect::<Vec<_>>();
    run(|c| matches!(c, '0'..='9' | 'a'..='f'), 7)
        || run(|c| c.is_ascii_digit(), 3)
        || after(&['/', '~']).iter().any(|rest| rest.starts_with(|c| word(c) || matches!(c, '.' | '~' | '-')))
        || after(&['.']).iter().any(|rest| (1..=5).contains(&rest.chars().take_while(|c| word(*c)).count()))
}

/// `docs/mobile-spec.md` as `mobile-spec.md`; `CI/CD` and addresses stay.
fn without_folders(s: &str) -> String {
    let of_path = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '@' | '-' | '/' | '~');
    let mut out = String::new();
    let mut rest = s;
    while let Some(at) = rest.find(of_path) {
        let run = &rest[at..];
        let run = &run[..run.find(|c| !of_path(c)).unwrap_or(run.len())];
        out.push_str(&rest[..at]);
        let is_path = run.starts_with(['/', '~', '.']) || run.matches('/').count() > 1;
        let short = run.rsplit_once('/').filter(|(_, name)| {
            !out.ends_with(':') && !name.is_empty() && (is_path || name.trim_end_matches('.').contains('.'))
        });
        out.push_str(short.map_or(run, |(_, name)| name));
        rest = &rest[at + run.len()..];
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
#[path = "title_tests.rs"]
mod tests;
