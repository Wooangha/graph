//! Code blocks in a message: where one starts and ends, and what is in it (docs/drawing-spec.md 1).
//! The chat, the inbox's folded replies and the backend must agree on this, so they all ask here.
//!
//! To find a message's blocks, go through its lines: where [`block`] gives one, go on at its `next`.
//! A line of a quote (`>`) never opens one.

use std::borrow::Cow;

/// The most columns an opening line, or the list item it is in, may be indented by.
const MAX_INDENT: usize = 12;

/// A code block of a message.
#[derive(Debug)]
pub struct Block<'a> {
    /// The first word after the opening mark, as written; empty when there is none.
    pub lang: &'a str,
    /// For a block that opens on a list item's line, what stands before its mark: `- `, `  1. `,
    /// `- [ ] `. Such a block is never drawn (spec 1.2).
    pub item: Option<&'a str>,
    /// Its lines, without the indentation they share, up to the opening line's.
    pub code: Vec<Cow<'a, str>>,
    /// How long those lines are as written, in bytes: with their indentation and the line breaks
    /// between them. What the size limit counts (spec 4).
    pub source_bytes: usize,
    /// Whether it has its closing line.
    pub closed: bool,
    /// The line after the block.
    pub next: usize,
}

/// The code block that line `at` opens. One that is never closed goes on to the last line.
///
/// `growing`: the last line has no line break yet and more may come (a draft), so it doesn't close
/// the block, though it is not in `code` either.
pub fn block<'a>(lines: &[&'a str], at: usize, growing: bool) -> Option<Block<'a>> {
    let open = Open::read(lines.get(at)?)?;
    let after = &lines[at + 1..];
    let end = after.iter().position(|line| open.is_closed_by(line));
    let next = end.map_or(lines.len(), |end| at + 1 + end + 1);
    let code = &after[..end.unwrap_or(after.len())];
    // As much from every line, so that the code keeps its own indentation.
    let written = code.iter().filter(|line| !line.trim().is_empty());
    let shared = written.map(|line| indent(line)).fold(open.column, usize::min);
    Some(Block {
        lang: open.lang,
        item: open.item,
        code: code.iter().map(|line| unindent(line, shared)).collect(),
        source_bytes: code.iter().map(|line| line.len()).sum::<usize>() + code.len().saturating_sub(1),
        closed: end.is_some() && !(growing && next == lines.len()),
        next,
    })
}

/// Whether a code block opens on `line`.
#[cfg_attr(not(feature = "gui"), allow(dead_code))]
pub fn opens(line: &str) -> bool {
    Open::read(line).is_some()
}

/// An opening line.
struct Open<'a> {
    item: Option<&'a str>,
    /// The column its mark stands in.
    column: usize,
    mark: char,
    len: usize,
    lang: &'a str,
}

impl<'a> Open<'a> {
    fn read(line: &'a str) -> Option<Self> {
        let text = line.trim_start();
        if indent(line) > MAX_INDENT {
            return None;
        }
        let in_item = item_text(text);
        let fence = in_item.unwrap_or(text);
        let mark = fence.chars().next().filter(|c| matches!(c, '`' | '~'))?;
        let len = fence.chars().take_while(|c| *c == mark).count();
        let info = &fence[len..];
        // With a backtick after them, the marks are inline code: ```a```.
        if len < 3 || (mark == '`' && info.contains('`')) {
            return None;
        }
        let before = &line[..line.len() - fence.len()];
        let lang = info.split_whitespace().next().unwrap_or_default();
        Some(Self { item: in_item.map(|_| before), column: columns(before), mark, len, lang })
    }

    fn is_closed_by(&self, line: &str) -> bool {
        let line = line.trim();
        line.len() >= self.len && line.chars().all(|c| c == self.mark)
    }
}

/// The text of the list item `line` starts, after its marker and task mark. The same markers as
/// `parse_bullet` and `parse_numbered` in `editor/markdown.rs`.
fn item_text(line: &str) -> Option<&str> {
    let rest = match line.bytes().take_while(u8::is_ascii_digit).count() {
        0 => line.strip_prefix(['-', '*', '+']),
        digits @ 1..=4 => line[digits..].strip_prefix(['.', ')']),
        _ => None,
    }?;
    let text = rest.strip_prefix(' ')?.trim_start();
    let task = ["[ ] ", "[x] ", "[X] "].iter().find_map(|mark| text.strip_prefix(mark));
    Some(task.map_or(text, str::trim_start))
}

/// A tab is four columns wherever it stands.
fn width(c: char) -> usize {
    if c == '\t' { 4 } else { 1 }
}

fn columns(text: &str) -> usize {
    text.chars().map(width).sum()
}

/// The columns of the whitespace `line` starts with.
fn indent(line: &str) -> usize {
    columns(&line[..line.len() - line.trim_start().len()])
}

/// `line` without up to `columns` columns of the whitespace it starts with. What is left of a tab
/// becomes spaces.
fn unindent(line: &str, columns: usize) -> Cow<'_, str> {
    let mut left = columns;
    for (at, c) in line.char_indices() {
        if left == 0 || !c.is_whitespace() {
            return line[at..].into();
        }
        if width(c) > left {
            return (" ".repeat(width(c) - left) + &line[at + c.len_utf8()..]).into();
        }
        left -= width(c);
    }
    "".into()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The first line's block: its language, code, item, `closed` and `next`.
    type Read = (String, Vec<String>, Option<String>, bool, usize);

    fn read(text: &str, growing: bool) -> Option<Read> {
        let lines: Vec<&str> = text.lines().collect();
        let b = block(&lines, 0, growing)?;
        let code = b.code.iter().map(|l| l.to_string()).collect();
        Some((b.lang.into(), code, b.item.map(Into::into), b.closed, b.next))
    }

    fn code(text: &str) -> Vec<String> {
        read(text, false).unwrap_or_else(|| panic!("no block: {text:?}")).1
    }

    #[test]
    fn an_opening_line_is_indented_by_at_most_twelve_columns() {
        for (indent, opens_here) in [
            ("", true),
            ("   ", true),
            ("    ", true),
            ("            ", true),
            ("             ", false),
            // A tab is four, wherever it stands.
            ("\t", true),
            ("\t\t\t", true),
            ("\t\t\t ", false),
            ("\t\t\t\t", false),
            (" \t", true),
            ("  \t  \t", true),
            ("  \t   \t", false),
            ("        \t", true),
            ("         \t", false),
        ] {
            for mark in ["```", "~~~", "- ```", "1. ~~~", "- [ ] ```"] {
                assert_eq!(opens(&format!("{indent}{mark}")), opens_here, "{indent:?} {mark}");
            }
        }
    }

    #[test]
    fn an_opening_line_has_three_marks_or_more_and_its_language() {
        for (line, lang) in [
            ("```", Some("")),
            ("```rust", Some("rust")),
            ("```  Chart  title=1 ", Some("Chart")),
            ("`````text", Some("text")),
            ("~~~", Some("")),
            ("~~~~ mermaid", Some("mermaid")),
            // A tilde block's line may have any mark after its own.
            ("~~~ a`b", Some("a`b")),
            ("~~~a~~~", Some("a~~~")),
            // Only like one.
            ("``", None),
            ("~~", None),
            ("```a```", None),
            ("``` a ` b", None),
            ("- ```a```", None),
            ("1. ```a``` 뒤", None),
            ("글 ```", None),
            ("", None),
            ("   ", None),
            // Quotes are left as they are, in an item too.
            ("> ```", None),
            ("> - ```", None),
            ("- > ```", None),
        ] {
            assert_eq!(read(line, false).map(|b| b.0).as_deref(), lang, "{line:?}");
            assert_eq!(opens(line), lang.is_some(), "{line:?}");
        }
    }

    #[test]
    fn lines_lose_the_opening_lines_columns_or_the_least_indented_lines() {
        for (text, lines) in [
            // Not indented: nothing goes.
            ("```\n  a\n\tb\n```", &["  a", "\tb"][..]),
            ("  ```\n  a\n    b\n  ```", &["a", "  b"]),
            // A line indented less than the opening line: all lose what it has.
            ("- [ ] ```py\n  def f():\n      return 1\n  ```", &["def f():", "    return 1"]),
            ("- ```py\ndef f():\n    return 1\n```", &["def f():", "    return 1"]),
            ("    ```py\ndef f():\n    return 1\n```", &["def f():", "    return 1"]),
            ("    ```\n  a\nb\n     c\n    ```", &["  a", "b", "     c"]),
            // Blank lines stay lines. They don't count, and lose no more than the others.
            ("    ```\n  a\n\n \n     \n    b\n    ```", &["a", "", "", "   ", "  b"]),
            ("  ```\n\n \n    \n  ```", &["", "", "  "]),
            // Whole tabs.
            ("\t```\n\ta\n\t\tb\n    c\n\t```", &["a", "\tb", "c"]),
            ("    ```\n\ta\n    ```", &["a"]),
            // Part of a tab: the columns left are spaces.
            ("  ```\n\ta\n \tb\n  \tc\n  ```", &["  a", "   b", "\tc"]),
            ("    ```\n\ta\n  b\n    ```", &["  a", "b"]),
            ("      ```\n\ta\n      b\n      ```", &["a", "  b"]),
            ("      ```\n\t\ta\n\t  b\n      ```", &["  a", "b"]),
            (" \t```\n\t\ta\n \tb\n```", &["   a", "b"]),
            // Only what a line starts with.
            ("  ```\na  b\n  ```", &["a  b"]),
        ] {
            assert_eq!(code(text), lines, "{text:?}");
        }
    }

    #[test]
    fn the_size_is_that_of_the_lines_as_written() {
        for (text, bytes) in [
            ("```\n```", 0),
            ("```", 0),
            ("```\n\n```", 0),
            ("```\n\n\n```", 1),
            ("```\na\nb\n```\n뒤", 3),
            ("```\na\nb", 3),
            ("```\n가나\n🙂\n```", 11),
            // The indentation counts, though it isn't in the code.
            ("    ```\n    a\n      b\n    ```", 13),
            // A tab is one byte, also where part of it is left as spaces.
            ("  ```\n\ta\n\t\tb\n  ```", 6),
            ("- ```\n  a\n  ```", 3),
        ] {
            let lines: Vec<&str> = text.lines().collect();
            assert_eq!(block(&lines, 0, false).unwrap().source_bytes, bytes, "{text:?}");
        }
    }

    #[test]
    fn a_closing_line_has_the_same_mark_as_long_and_nothing_else() {
        for (last, closes) in [
            ("```", true),
            ("`````", true),
            ("```  ", true),
            // Its indentation has no limit.
            ("                    ```", true),
            ("\t\t\t\t\t```", true),
            ("``", false),
            ("~~~", false),
            ("```rust", false),
            ("``` .", false),
            ("- ```", false),
        ] {
            let (_, code, _, closed, next) = read(&format!("```\na\n{last}\n뒤"), false).unwrap();
            assert_eq!(closed, closes, "{last:?}");
            assert_eq!((code.len(), next), if closes { (1, 3) } else { (3, 4) }, "{last:?}");
        }
        assert!(read("~~~\n```\n~~~", false).unwrap().3);
    }

    #[test]
    fn a_longer_fence_keeps_a_block_inside_as_its_text() {
        assert_eq!(code("````text\n```chart\n{}\n```\n````\n뒤"), ["```chart", "{}", "```"]);
        assert_eq!(code("~~~text\n```chart\n{}\n```\n~~~\n뒤"), ["```chart", "{}", "```"]);
        assert_eq!(code("- ````text\n  ```chart\n  {}\n  ```\n  ````\n뒤"), ["```chart", "{}", "```"]);
    }

    #[test]
    fn a_block_opens_on_a_list_items_line() {
        for (item, line) in [
            ("- ", "a"),
            ("* ", "a"),
            ("+ ", "a"),
            ("1. ", "a"),
            ("1) ", "a"),
            ("2026. ", "a"),
            ("- [ ] ", "a"),
            ("* [x] ", "a"),
            ("1. [X] ", "a"),
            ("  - ", "a"),
            ("-   ", "a"),
            ("- [ ]  ", "a"),
            // A tab is four columns here too: the marks stand in 6 and 7.
            ("- \t", "  a"),
            ("\t1. ", " a"),
        ] {
            let indent = " ".repeat(columns(item));
            let text = format!("{item}```chart\n{indent}{line}\n{indent}- ```\n```\n뒤");
            let read = read(&text, false).unwrap_or_else(|| panic!("{item:?}"));
            assert_eq!(read, ("chart".into(), vec![line.into(), "- ```".into()], Some(item.into()), true, 4));
        }
        for line in ["-```", "1.```", "12345. ```", "a. ```", "- - ```", "- 1. ```", "- [y] ```", "- [ ]```", "-\t```"]
        {
            assert!(!opens(line), "{line:?}");
        }
        assert!(read("  ```\n```", false).unwrap().2.is_none());
    }

    #[test]
    fn a_draft_closes_a_block_only_with_the_line_break() {
        for (text, growing, closed) in [
            ("```\na\n```", false, true),
            ("```\na\n```", true, false),
            // The line is over: whatever comes next, this one closed it.
            ("```\na\n```\n", false, true),
            ("```\na\n```\n뒤", true, true),
            ("```\na", false, false),
            ("```\na", true, false),
        ] {
            let (_, code, _, is_closed, _) = read(text, growing).unwrap();
            assert_eq!(is_closed, closed, "{text:?} {growing}");
            assert_eq!(code, ["a"], "{text:?} {growing}");
        }
        // Nothing after the opening line.
        for growing in [false, true] {
            assert_eq!(read("```rust", growing), Some(("rust".into(), vec![], None, false, 1)));
        }
    }

    #[test]
    fn lines_may_end_in_crlf() {
        let read = read("  ```rust\r\n  a\r\n\r\n    b\r\n  ```\r\n뒤\r\n", false);
        assert_eq!(read, Some(("rust".into(), vec!["a".into(), "".into(), "  b".into()], None, true, 5)));
        // Half of the closing line's break: it closes nothing in a draft yet, and isn't code.
        let lines: Vec<&str> = "```\r\na\r\n```\r".lines().collect();
        let b = block(&lines, 0, true).unwrap();
        assert_eq!((b.code.len(), b.closed), (1, false));
    }
}
