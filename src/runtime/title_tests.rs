use std::time::{Duration, Instant};

use super::*;

fn asked(text: &str, to: &str) -> Option<String> {
    request_title(text, Party::Node(1), to)
}

#[test]
fn an_agents_request_is_named_by_what_it_asks_for() {
    // The table of phone-screens spec 2.2.
    for (text, to, title) in [
        (
            "## 목표\n장바구니에서 가끔 실패하는 시험 셋을 고쳐 주세요. main은 3f2a91c입니다.",
            "dev",
            Some("장바구니에서 가끔 실패하는 시험 셋을 고쳐 주세요"),
        ),
        (
            "## 검토 요청: 결제 화면 2단계 (shop-pay 81d0c2e)\n\n브랜치를 봐 주세요.",
            "qa",
            Some("검토 요청: 결제 화면 2단계"),
        ),
        (
            "주문 목록은 main에 넣었어요. 이어서 배송 조회 화면을 만들어 주세요.",
            "dev",
            Some("이어서 배송 조회 화면을 만들어 주세요"),
        ),
        (
            "qa, 고마워요. 고친 곳만 다시 보고 통과 여부를 판정해 주세요.",
            "qa",
            Some("고친 곳만 다시 보고 통과 여부를 판정해 주세요"),
        ),
        (
            "## 배경\n사용자가 불편해해요.\n## 부탁\ndocs/pay-spec.md를 지금 코드와 대조해 주세요.",
            "qa",
            Some("pay-spec.md를 지금 코드와 대조해 주세요"),
        ),
        ("파일은 고치지 말고 읽기만 해 주세요.", "qa", Some("파일은 고치지 말고 읽기만 해 주세요")),
        ("```rust\nfn main() {}\n```", "qa", None),
        // Its rules, one by one.
        ("## 구현 단위: 그리기 D1 차트 읽기\n본문", "dev", Some("구현 단위: 그리기 D1 차트 읽기")),
        ("Please fix the login test. It fails on Windows.", "dev", Some("Please fix the login test")),
        ("Hi! Can you compare both parsers for me?", "dev", Some("Can you compare both parsers for me?")),
        (
            "| a | b |\n|---|---|\n> 인용한 말\n---\n<br>\n남은 문장은 이것뿐입니다.",
            "dev",
            Some("남은 문장은 이것뿐입니다"),
        ),
        (
            "\"그대로 두세요. 바꾸지 마세요.\"라는 글을 지워 주세요.",
            "dev",
            Some("\"그대로 두세요. 바꾸지 마세요.\"라는 글을 지워 주세요"),
        ),
        ("안녕하세요. 결제 화면의 단추를 크게 만들어 주세요.", "dev", Some("결제 화면의 단추를 크게 만들어 주세요")),
        (
            "그리고 CI/CD 설정을 https://example.com/a/b 글과 맞춰 주세요.",
            "dev",
            Some("CI/CD 설정을 https://example.com/a/b 글과 맞춰…"),
        ),
        // Only a name that is spoken to goes.
        ("qa 화면의 단추를 크게 만들어 주세요.", "qa", Some("qa 화면의 단추를 크게 만들어 주세요")),
        ("qa님 결제 화면을 다시 확인해 주세요.", "qa", Some("결제 화면을 다시 확인해 주세요")),
        ("- 첫 번째 할 일입니다\n- 두 번째 할 일입니다", "dev", Some("첫 번째 할 일입니다")),
        ("", "dev", None),
        ("ok", "dev", None),
    ] {
        assert_eq!(asked(text, to).as_deref(), title, "{text}");
    }
    let long = asked(&format!("{}을 고쳐 주세요.", "가나다라 ".repeat(20)), "dev").unwrap();
    assert_eq!(long.chars().count(), TITLE_CHARS);
    assert!(long.ends_with('…'));
}

#[test]
fn the_users_request_is_named_by_its_first_line() {
    let copy = |name: &str| format!("[{name}](<file:///home/u/.wovi/graphs/g-attachments/2026-12/{name}>)");
    let picture = format!("!{}", copy("a.png"));
    for (text, title) in [
        ("\n\n**더** 잘해봐\n둘째 줄".to_string(), Some("더 잘해봐")),
        (format!("이걸 봐 주세요\n\n{picture}\n{}", copy("b.txt")), Some("이걸 봐 주세요")),
        (format!("{picture}\n{}", copy("b \\[1\\].txt")), Some("첨부 2개")),
        (format!("{picture} 이 그림이요"), Some("이 그림이요")),
        // Their own links are their words.
        ("[규약](docs/spec.md) 읽어 봐".into(), Some("규약 읽어 봐")),
        ("[로그](file:///home/u/log.txt)".into(), Some("로그")),
        ("```\ncode\n```".into(), Some("코드")),
        ("   \n".into(), None),
        ("\u{3164}\u{2800}".into(), None),
    ] {
        assert_eq!(request_title(&text, Party::User, "dev").as_deref(), title, "{text}");
    }
    let files = vec![copy("a.png"); 40].join("\n");
    assert_eq!(request_title(&files, Party::User, "").as_deref(), Some("첨부 40개"), "longer than what is looked at");
}

#[test]
fn a_given_title_is_one_clean_line() {
    let long = "가".repeat(41);
    for (given, title) in [
        ("첨부 올리기 검토", Some("첨부 올리기 검토".to_string())),
        (long.as_str(), Some(format!("{}…", "가".repeat(39)))),
        ("Fix the\nlogin\r\n test", Some("Fix the login test".into())),
        ("\u{202E}숨은\u{200B} 문자", Some("숨은 문자".into())),
        ("**굵은** `제목`", Some("굵은 제목".into())),
        ("**", Some("**".into())),
        ("\u{3164}", None),
        ("\u{115F}\u{1160}\u{FFA0}\u{2800}\u{00AD} ", None),
        (" \n ", None),
        ("", None),
    ] {
        assert_eq!(given_title(given), title.filter(|t| !t.is_empty()), "{given:?}");
    }
}

#[test]
fn a_long_text_takes_no_long_time() {
    const MB: usize = 1 << 20;
    let full = |piece: &str| piece.repeat(MB / piece.len());
    let mut texts: Vec<String> = [
        "*",
        "[",
        "**a _b ",
        ">",
        "![",
        "](",
        "[a](",
        "`",
        "_a",
        "(",
        "1",
        "/",
        "~",
        "a.",
        "가. ",
        "\"",
        "<",
        "|",
        "#",
        "\\",
        "[\\",
        "[a](<file://",
        "- ",
        "해 주세요. ",
        "[a](b)",
        "\n",
        "[\n",
        ">\n",
        "| a |\n",
        "목표: ",
    ]
    .map(full)
    .into();
    texts.push(format!("```\n{}", full("a b\n")));
    texts.push(full(&format!("{}\n", "[".repeat(400))));
    texts.push(full(&format!("{}\n", "[](".repeat(133))));
    texts.push(full(&format!("{}\n", "**a _b ".repeat(57))));
    let mut slowest = (Duration::ZERO, "");
    for text in &texts {
        let once = || {
            let began = Instant::now();
            request_title(text, Party::Node(1), "dev");
            request_title(text, Party::User, "dev");
            given_title(text);
            first_line(text, 60);
            began.elapsed()
        };
        // The computer may be busy; what is slow by itself is so each time.
        let took = [once(), once(), once()].into_iter().min().unwrap();
        assert!(took < Duration::from_millis(500), "{took:?} for {:?}", head(text, 40));
        slowest = slowest.max((took, head(text, 12)));
    }
    println!("the slowest: {slowest:?}");
}
