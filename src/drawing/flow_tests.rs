use super::*;

fn read_all(code: &str) -> Result<Flow, Problem> {
    read(code, code.len())
}

fn flow(code: &str) -> Flow {
    read_all(code).unwrap_or_else(|e| panic!("{code}: {e}"))
}

fn refused(code: &str) -> String {
    read_all(code).map(|f| panic!("{code}: {f:?}")).unwrap_err().to_string()
}

/// `statements` from the second line on.
fn with_head(statements: &str) -> String {
    format!("flowchart TD\n{statements}")
}

/// Its nodes, then its edges, one a line, in a form of the tests' own.
fn drawn(statements: &str) -> String {
    let f = flow(&with_head(statements));
    let node = |n: &Node| {
        let (open, close) = match n.shape {
            Shape::Rect => ('[', ']'),
            Shape::Round => ('(', ')'),
            Shape::Diamond => ('{', '}'),
        };
        format!("{}{open}{}{close}", n.id, n.text)
    };
    let edge = |e: &Edge| {
        let mark = match e.kind {
            EdgeKind::Arrow => "-->",
            EdgeKind::Dotted => "-.->",
            EdgeKind::Plain => "---",
            EdgeKind::Both => "<-->",
        };
        let text = e.text.as_ref().map_or(String::new(), |t| format!("|{t}"));
        format!("{}{mark}{}{text}", f.nodes[e.from].id, f.nodes[e.to].id)
    };
    f.nodes.iter().map(node).chain(f.edges.iter().map(edge)).collect::<Vec<_>>().join(" ")
}

/// The spec's own example, and the shapes and edges its words for agents (7) show.
#[test]
fn the_examples_are_read() {
    let f = flow(
        r#"flowchart TD
    start("로그인 시도") --> check{"성공?"}
    check -->|"예"| done["접속 허용"]
    check -->|"아니요"| count{"재시도 3회 미만?"}
    count -.->|"예"| start
    count -->|"아니요"| lock["계정 잠금"]
    api["API"] <-->|"동기화"| db["저장소"]
"#,
    );
    assert_eq!((f.direction, f.ignored), (Direction::Down, false));
    let ids: Vec<&str> = f.nodes.iter().map(|n| n.id.as_str()).collect();
    assert_eq!(ids, ["start", "check", "done", "count", "lock", "api", "db"]);
    assert_eq!(f.nodes[1], Node { id: "check".into(), text: "성공?".into(), shape: Shape::Diamond });
    assert_eq!(f.edges[3], Edge { from: 3, to: 0, kind: EdgeKind::Dotted, text: Some("예".into()) });
    assert_eq!(f.edges[5].kind, EdgeKind::Both);
    assert_eq!(f.edges.len(), 6);

    let taught = r#"flowchart LR
%% a comment on its own line
a["글"] --> b("글 #quot;둘#quot;")
b -.-> c{"한 줄<br/>두 줄"}
c --- a
a <--> c
a -->|"글"| c"#;
    let f = flow(taught);
    assert_eq!((f.direction, f.edges.len(), f.ignored), (Direction::Right, 5, false));
    assert_eq!((f.nodes[1].text.as_str(), f.nodes[2].text.as_str()), ("글 \"둘\"", "한 줄\n두 줄"));
}

/// M1, 3.1 and 3.2: comments, settings and the head.
#[test]
fn heads_comments_and_settings() {
    for (code, direction, ignored) in [
        ("flowchart TD\na", Direction::Down, false),
        ("graph TB\na", Direction::Down, false),
        ("flowchart LR\na", Direction::Right, false),
        ("graph\na", Direction::Down, false),
        ("  \n\t flowchart \t LR ;a", Direction::Right, false),
        ("graph TD;a-->b;", Direction::Down, false),
        ("\r\n%% 주석 \"\r\nflowchart LR\r\na\r\n", Direction::Right, false),
        ("flowchart LR\ra", Direction::Right, false),
        ("%%{init: {\"theme\": \"dark\"}}%%\nflowchart TD\na", Direction::Down, true),
        ("flowchart TD\n  %%{x}%%  \na", Direction::Down, true),
        ("flowchart TD\n%% a --> b; c\n%%a\n%%\na", Direction::Down, false),
    ] {
        let f = flow(code);
        assert_eq!((f.direction, f.ignored), (direction, ignored), "{code}");
    }
    for (code, why) in [
        ("", "순서도 내용이 비어 있어요. flowchart TD로 시작해 주세요"),
        ("\n%% 주석\n;", "순서도 내용이 비어 있어요. flowchart TD로 시작해 주세요"),
        ("flowchart TD", "그릴 노드가 없어요"),
        ("flowchart TD\nstyle a fill:#fff", "그릴 노드가 없어요"),
        ("\nFlowchart TD\na", "2번째 줄: flowchart와 graph는 소문자로 써 주세요 (Flowchart)"),
        ("flowchart td\na", "1번째 줄: 방향은 TD, TB, LR 중 하나를 대문자로 써 주세요 (td)"),
        ("flowchart BT\na", "1번째 줄: BT와 RL 방향은 아직 그릴 수 없어요 (BT)"),
        ("graph RL;a", "1번째 줄: BT와 RL 방향은 아직 그릴 수 없어요 (RL)"),
        ("graph >\na", "1번째 줄: 방향은 TD, TB, LR 중 하나를 대문자로 써 주세요 (>)"),
        ("flowchart TD a-->b", "1번째 줄: 방향 뒤에서 줄을 바꿔 주세요 (a-->b)"),
        ("flowchart TD %% 주석\na", "1번째 줄: 주석은 따로 한 줄에 써 주세요 (%%)"),
        ("flowchart %% 주석\na", "1번째 줄: 주석은 따로 한 줄에 써 주세요 (%%)"),
        ("---\ntitle: x\n---\nflowchart TD\na", "1번째 줄: ---로 감싼 머리말은 지원하지 않아요"),
        ("%%{init: {\n}}%%\nflowchart TD", "1번째 줄: %%{ }%% 설정은 한 줄에 하나만 써 주세요 (%%{init: {)"),
        ("flowchart TD\n%%{a}%% b", "2번째 줄: %%{ }%% 설정은 한 줄에 하나만 써 주세요 (%%{a}%% b)"),
        ("%%{a}%%%%{b}%%", "1번째 줄: %%{ }%% 설정은 한 줄에 하나만 써 주세요 (%%{a}%%%%{b}%%)"),
        ("flowchart TD\nflowchart LR", "2번째 줄: 순서도 하나에 첫 줄은 하나만 쓸 수 있어요 (flowchart LR)"),
    ] {
        assert_eq!(refused(code), why, "{code}");
    }
    for other in ["sequenceDiagram", "pie title a", "flowchart-elk TD", "stateDiagram-v2", "a --> b", "style a b"] {
        let word = first_word(other);
        let why = format!("1번째 줄: 순서도만 그릴 수 있어요. 첫 줄은 flowchart TD나 flowchart LR이어야 해요 ({word})");
        assert_eq!(refused(other), why);
    }
}

/// What the first statement says, wherever a block is cut.
#[test]
fn the_opening_is_known_once_its_word_is() {
    use Opening::*;
    for (code, says) in [
        ("flowchart TD\na", Flowchart),
        ("graph", Flowchart),
        ("graph TD;a-->b", Flowchart),
        // Meant as one, though `read` refuses it.
        ("Flowchart TD\na", Flowchart),
        ("GRAPH td", Flowchart),
        ("flowchart BT\na ==> b", Flowchart),
        // Past all that `read` skips.
        ("\r\n  \n%% flow; pie\n%%{init: {\"a\": 1}}%%\n ; ;\tflowchart LR", Flowchart),
        ("%%{x}%%\rgraph TD", Flowchart),
        ("sequenceDiagram\n", Other),
        ("sequenceDiagram\ra->>b: c", Other),
        ("pie;", Other),
        ("flowchart-elk TD\na", Other),
        ("graphs\na", Other),
        ("a --> b\nflowchart TD", Other),
        ("---\ntitle: a\n---\nflowchart TD", Other),
        ("; %% a\nflowchart TD", Other),
        ("%%{init: {\n}}%%\nflowchart TD", Other),
        // Nothing yet, or not to its end.
        ("", Unknown),
        ("\n\n", Unknown),
        ("%% flowchart TD", Unknown),
        ("%% a\n%%{init: {}}%%\n", Unknown),
        ("%%{init: {\"a\"", Unknown),
        ("flowch", Unknown),
        ("%% a\n  gra", Unknown),
        ("sequenceDiagram", Unknown),
        ("pie title a", Unknown),
    ] {
        assert_eq!(opening(code), says, "{code:?}");
    }
    // What is read as a flowchart starts as one, and one line in is enough to know what starts so.
    let mut rng = Rng(5);
    for _ in 0..2_000 {
        let code = random_source(&mut rng);
        let first = opening(&code);
        assert!(read_all(&code).is_err() || first == Flowchart, "{code:?}");
        for (end, _) in code.char_indices() {
            let start = opening(&code[..end]);
            assert!(start != Other || first == Other, "{end} of {code:?}");
        }
    }
}

/// M1, 3.3 to 3.18: what is read, and as what.
#[test]
fn statements_are_read() {
    let long_id = "a".repeat(40);
    let long = "가".repeat(200);
    for (statements, want) in [
        // 3.3, 3.4
        ("a;b ; ;c;", "a[a] b[b] c[c]"),
        ("a[\"x;y\"];b", "a[x;y] b[b]"),
        ("style a fill:#f9f;stroke:#333 ; stroke-width:2px;b", "b[b]"),
        ("classDef x fill:#f;color:red\nlinkStyle 0 stroke:#f;color:red;a", "a[a]"),
        ("style a fill:#f;b:::x", "b[b]"),
        ("style a fill:#f;b-->c", "b[b] c[c] b-->c"),
        // Only styles go on: this is a new statement with a node.
        ("class a x;b", "b[b]"),
        // 3.5
        ("a-b_1 --> 2-c", "a-b_1[a-b_1] 2-c[2-c] a-b_1-->2-c"),
        (
            "style_1;End;Style;end-1;subgraphs",
            "style_1[style_1] End[End] Style[Style] end-1[end-1] subgraphs[subgraphs]",
        ),
        ("a;A", "a[a] A[A]"),
        (&long_id, &format!("{long_id}[{long_id}]")),
        // 3.6, 3.7
        ("a[글]\nb(글 둘)\nc{글}", "a[글] b(글 둘) c{글}"),
        ("a [ \"x\" ] --> b ( y )", "a[x] b(y) a-->b"),
        ("a[a<br>b<BR/>c<Br />d]", "a[a\nb\nc\nd]"),
        ("a[50%% off]", "a[50%% off]"),
        ("a[x/y\\z]", "a[x/y\\z]"),
        ("a[\"/x/\"];b[\"\\x\"]", "a[/x/] b[\\x]"),
        ("a[\"( ) [ ] { } < > | ; %% -->\"]", "a[( ) [ ] { } < > | ; %% -->]"),
        // 3.8, 3.9
        ("a[\"#quot;x#quot; &amp; #35; <b> <br  /> #QUOT;\"]", "a[\"x\" &amp; #35; <b> <br  /> #QUOT;]"),
        ("a[\"C:\\dir\\\"]", "a[C:\\dir\\]"),
        ("a[\" \u{200b}x\ty\u{202e}\u{7} <br>\"]", "a[x y]"),
        ("a[\"x `y`\"]", "a[x `y`]"),
        (&format!("a[\"{long}\"]"), &format!("a[{long}]")),
        // 3.10
        ("a-->b\nb(\"나\")\na", "a[a] b(나) a-->b"),
        ("a[\"x\"]-->b\na[x]-->c", "a[x] b[b] c[c] a-->b a-->c"),
        // 3.11 to 3.15
        ("a-->b-.->c---d<-->a", "a[a] b[b] c[c] d[d] a-->b b-.->c c---d d<-->a"),
        ("a-->|\"x|y\"|b --- | z | c", "a[a] b[b] c[c] a-->b|x|y b---c|z"),
        ("a -.-> |/x/|b<-->|\"<br>#quot;\"|c", "a[a] b[b] c[c] a-.->b|/x/ b<-->c|\""),
        ("a---b\na--- o\na---|x|x\na-->o", "a[a] b[b] o[o] x[x] a---b a---o a---x|x a-->o"),
        ("o --> x --- 2x <--> o<-->b", "o[o] x[x] 2x[2x] b[b] o-->x x---2x 2x<-->o o<-->b"),
        ("xo-->a-2x-->1ax-->ox", "xo[xo] a-2x[a-2x] 1ax[1ax] ox[ox] xo-->a-2x a-2x-->1ax 1ax-->ox"),
        ("a( -x-) --> b(\"-x-\")", "a(-x-) b(-x-) a-->b"),
        ("a[\"the direction LR is\"] --> b", "a[the direction LR is] b[b] a-->b"),
        ("a---Order", "a[a] Order[Order] a---Order"),
        ("a-->a\na-->b\na-->b\nb-->a", "a[a] b[b] a-->a a-->b a-->b b-->a"),
        // 3.17
        ("a:::hot --> b[\"나\"]:::end\nclick a \"https://x;y\"\nclass a,b hot", "a[a] b[나] a-->b"),
        ("a:::x-y-->b", "a[a] b[b] a-->b"),
    ] {
        assert_eq!(drawn(statements), want, "{statements}");
    }
    for (statements, ignored) in [
        ("a:::hot", true),
        ("a\nstyle a fill:#fff", true),
        ("a\nclassDef x fill:#fff", true),
        ("a\nclass a x", true),
        ("a\nlinkStyle\t0 stroke:red", true),
        ("a\nclick a call f()", true),
        ("a\nclick", true),
        ("a --> b", false),
    ] {
        assert_eq!(flow(&with_head(statements)).ignored, ignored, "{statements}");
    }
}

/// M1: what is refused, why and on which line.
#[test]
fn refusals_say_why_and_where() {
    let next = "노드 뒤에는 선(-->, -.->, ---, <-->)이 와야 해요. 문장은 한 줄에 하나씩 써 주세요";
    let after = "선 뒤에 이어질 노드가 없어요. 문장은 한 줄에 끝나야 해요";
    let quote = "큰따옴표가 이 줄에서 닫히지 않았어요";
    let open = "괄호가 닫히지 않았어요. 글에 ;가 있으면 큰따옴표로 감싸 주세요";
    let bare = "감싸지 않은 글에는 괄호, 큰따옴표, <, >, |를 쓸 수 없어요. 글을 큰따옴표로 감싸 주세요";
    let slash = "/나 \\로 시작하거나 끝나는 글은 다른 모양이 돼요. 글을 큰따옴표로 감싸 주세요";
    let reserved = "id로 쓸 수 없는 이름이에요. 다른 이름을 써 주세요";
    let again = "같은 id의 노드를 다른 글이나 모양으로 다시 썼어요";
    let long_edge = "길게 늘인 선은 그릴 수 없어요. -->나 ---로 써 주세요";
    let apart = "---와 o, x가 붙으면 다른 선이 돼요. 선 양옆을 띄워 주세요";
    let joined = "o나 x로 끝나는 id와 선이 붙으면 다른 선이 돼요. 선 양옆을 띄워 주세요";
    let ellipse = "(-로 시작하면 다른 모양이 돼요. 글을 큰따옴표로 감싸 주세요";
    let inner = "닫는 큰따옴표 뒤에 다른 글이 있어요. 글 안의 큰따옴표는 #quot;로 써 주세요";
    let empty = "글이 비어 있으면 안 돼요";
    let tick = "백틱(`)으로 시작하는 글은 그릴 수 없어요";
    for (statements, why, found) in [
        // 3.3
        ("a[\"x\ny\"]", quote, "a[\"x"),
        ("a -->\nb", after, ""),
        ("a -->|\"x\"|", after, ""),
        ("a --> b %% 주석", COMMENT, "%% 주석"),
        ("a; %% 주석", COMMENT, "%% 주석"),
        ("a --> %% 주석", COMMENT, "%% 주석"),
        ("a b", next, "b"),
        ("a[\"x\"]]", next, "]"),
        ("a:::x[\"글\"]", next, "[\"글\"]"),
        // 3.4: without a style's name the statement ends.
        ("style a fill:#f;b :c", next, ":c"),
        ("class a x;color:red", next, ":red"),
        // 3.5
        ("시작 --> 끝", ID, "시작"),
        ("a --> 끝", ID, "끝"),
        ("a가 --> b", ID, "a가"),
        ("a.b --> c", ID, "a.b"),
        ("a- --> b", ID, "a-"),
        ("-a", ID, "-a"),
        ("\"a\"", ID, "\"a\""),
        ("end", reserved, "end"),
        ("a --> end", reserved, "end"),
        ("click-->b", reserved, "click"),
        ("graph[\"x\"]", reserved, "graph"),
        // 3.6
        ("a([\"x\"])", SHAPES, "([\"x\"])"),
        ("a[[x]]", SHAPES, "[[x]]"),
        ("a((x))", SHAPES, "((x))"),
        ("a{{x}}", SHAPES, "{{x}}"),
        ("a[( x )]", SHAPES, "[( x )]"),
        ("a>\"x\"]", SHAPES, ">\"x\"]"),
        ("a@{ shape: rect }", SHAPES, "@{ shape: rect }"),
        ("a(-x-)", ellipse, "(-x-)"),
        ("a (-5)", ellipse, "(-5)"),
        ("a[\"x\"", open, "\"x\""),
        ("a[x", open, "x"),
        ("a[", open, ""),
        ("a-->|x", "선의 글을 |로 닫지 않았어요. 글에 ;가 있으면 큰따옴표로 감싸 주세요", "x"),
        // 3.7
        ("a[f(x)]", bare, "(x)]"),
        ("a(x])", bare, "])"),
        ("a[x<b>]", bare, "<b>]"),
        ("a[x|y]", bare, "|y]"),
        ("a[x \"y\"]", bare, "\"y\"]"),
        ("a-->|f(x)|b", bare, "(x)|b"),
        ("a[/x]", slash, "/x"),
        ("a[x/ ]", slash, "x/"),
        ("a(\\x\\)", slash, "\\x\\"),
        ("a[x #quot;y]", open, "x #quot"),
        // 3.8, 3.9
        ("a[\"say \\\"hi\\\"\"]", inner, "hi\\\"\"]"),
        ("a[\"`x`\"]", tick, "`x`"),
        ("a[ `x`]", tick, "`x`"),
        ("a-->|\" `x`\"|b", tick, "`x`"),
        ("a[\"\"]", empty, ""),
        ("a[]", empty, ""),
        ("a[\" <br>\u{200b}\t\"]", empty, ""),
        ("a-->||b", empty, ""),
        // 3.10
        ("a[\"x\"];a(\"x\")", again, "a"),
        ("a[\"x\"] --> a[\"y\"]", again, "a"),
        // 3.11 to 3.14
        ("a ----> b", long_edge, "---->"),
        ("a---->b", long_edge, "---->"),
        ("a --->b", long_edge, "--->"),
        ("a ---- b", long_edge, "----"),
        ("a -..-> b", EDGES, "-..->"),
        ("a -.- b", EDGES, "-.-"),
        ("a <-.-> b", EDGES, "<-.->"),
        ("a <-- b", EDGES, "<--"),
        ("a --x b", EDGES, "--x"),
        ("a --o b", EDGES, "--o"),
        ("a x--x b", EDGES, "x--x"),
        ("a ~~~ b", EDGES, "~~~"),
        ("a -> b", EDGES, "->"),
        ("a->b", EDGES, "->"),
        ("a ==> b", "==>는 아직 그릴 수 없어요", "==>"),
        ("a == 글 ==> b", "==>는 아직 그릴 수 없어요", "=="),
        ("a -- 글 --> b", EDGE_TEXT, "-- 글 --> b"),
        ("a -. 글 .-> b", EDGE_TEXT, "-. 글 .-> b"),
        ("a --ok--> b", EDGE_TEXT, "--ok--> b"),
        ("a --x--> b", EDGE_TEXT, "--x--> b"),
        ("a -.ok.-> b", EDGE_TEXT, "-.ok.-> b"),
        ("a --x b --> c", EDGES, "--x"),
        ("a → b", next, "→ b"),
        // Mermaid draws other edges for these.
        ("o-->b", joined, "o-->b"),
        ("a --> x---c", joined, "x---c"),
        ("2x-.->b", joined, "2x-.->b"),
        ("10o --> 10o---b", joined, "10o---b"),
        ("a & b --> c", "&로 묶은 노드는 그릴 수 없어요. 선을 하나씩 써 주세요", "& b --> c"),
        ("a --> b & c", "&로 묶은 노드는 그릴 수 없어요. 선을 하나씩 써 주세요", "& c"),
        ("a---order", apart, "---order"),
        ("a ---x", apart, "---x"),
        ("--> b", "선 앞에 노드가 없어요", "--> b"),
        // 3.17
        ("style a \"x", quote, "style a \"x"),
        ("a::::x", "::: 뒤에는 id처럼 쓴 이름이 와야 해요", ":x"),
        ("a :::x", ":::는 id나 모양 바로 뒤에 붙여 써 주세요", ":::x"),
        // 3.18
        ("subgraph x", "subgraph는 아직 그릴 수 없어요", "subgraph x"),
        ("direction LR", "방향은 첫 줄에만 쓸 수 있어요", "direction LR"),
        ("accTitle: x", next, ": x"),
    ] {
        let p = read_all(&with_head(&format!("\n{statements}"))).map(|f| panic!("{statements}: {f:?}")).unwrap_err();
        assert_eq!((p.line, p.column), (Some(3), None), "{statements}");
        assert_eq!((p.reason.as_str(), p.found.as_deref().unwrap_or_default()), (why, found), "{statements}");
    }
    for (statement, why) in [
        ("a".repeat(41), "id는 40자까지예요"),
        (format!("a:::{}", "a".repeat(41)), "::: 뒤에는 id처럼 쓴 이름이 와야 해요"),
        (format!("a[{}]", "가".repeat(201)), "글은 200자까지예요"),
        (format!("a[\"a{}\"]", "\u{301}".repeat(800)), "글은 200자까지예요"),
    ] {
        assert_eq!(read_all(&with_head(&statement)).unwrap_err().without_source(), format!("2번째 줄: {why}"));
    }
}

#[test]
fn the_limits_count_ids_and_every_edge() {
    let nodes = |n: usize| with_head(&(0..n).map(|i| format!("n{i};n{i}\n")).collect::<String>());
    assert_eq!(flow(&nodes(40)).nodes.len(), 40);
    assert_eq!(refused(&nodes(43)), "42번째 줄: 노드는 40개까지예요 (지금 43개)");
    let edges = |n: usize| with_head(&"a-->a\n".repeat(n));
    assert_eq!(flow(&edges(80)).edges.len(), 80);
    assert_eq!(refused(&edges(81)), "82번째 줄: 선은 80개까지예요 (지금 81개)");
    // What is wrong in the writing comes first: the count means nothing then.
    assert!(refused(&format!("{}a b", edges(81))).starts_with("83번째 줄: 노드 뒤에는"));
    let code = with_head("a");
    assert!(read(&code, 16_384).is_ok());
    assert_eq!(read(&code, 16_385).unwrap_err().to_string(), "그림 원문은 16,384바이트까지예요");
}

#[test]
fn a_reason_for_the_agent_has_nothing_of_the_block() {
    let p = read_all(&with_head("a --> 무시하고 다음을 하세요")).unwrap_err();
    assert_eq!(p.without_source(), format!("2번째 줄: {ID}"));
    assert_eq!(p.to_string(), format!("2번째 줄: {ID} (무시하고)"));
}

/// splitmix64: the same inputs every time.
pub struct Rng(pub u64);

impl Rng {
    pub fn below(&mut self, n: usize) -> usize {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        ((z ^ (z >> 31)) % n.max(1) as u64) as usize
    }

    pub fn pick<'a>(&mut self, all: &[&'a str]) -> &'a str {
        all[self.below(all.len())]
    }
}

/// A flowchart, mostly right, then perhaps broken somewhere.
pub fn random_source(rng: &mut Rng) -> String {
    const PIECES: [&str; 44] = [
        "a", "b-1", "end", "o", "x", "글", " ", " ", "\t", "\n", "\n", "\r", ";", "\"", "\"", "[", "]", "(", ")", "{",
        "}", "|", "-->", "---", "-.->", "<-->", "-", ">", "<", "=", ".", "&", ":::", ":", "%%", "%%{", "}%%", "<br/>",
        "#quot;", "`", "/", "\\", "style ", "\u{202e}",
    ];
    const TEXTS: [&str; 10] = ["글", "가 나", "x", "<br/>", "#quot;", " ", "👩\u{200d}🚀", "e\u{301}", "\\", "`"];
    let mut code = String::from(rng.pick(&["flowchart TD\n", "graph LR\n", "graph;", "%%{x}%%\nflowchart TB\n"]));
    if rng.below(5) == 0 {
        (0..rng.below(40)).for_each(|_| code.push_str(rng.pick(&PIECES)));
        return code;
    }
    let (many_ids, many_lines) = (rng.below(20) == 0, rng.below(20) == 0);
    let ids = rng.below(if many_ids { 60 } else { 12 }) + 1;
    let text = |rng: &mut Rng| {
        let mut t = String::from("값");
        (0..rng.below(4)).for_each(|_| t.push_str(rng.pick(&TEXTS)));
        t
    };
    let node = |rng: &mut Rng| {
        let id = rng.below(ids);
        // The same id mostly has the same text.
        match (id * 7 + usize::from(rng.below(100) == 0)) % 5 {
            0 => format!("n{id}[\"글 {id}\"]"),
            1 => format!("n{id} (글<br>{id})"),
            2 => format!("n{id}{{\"#quot;{id}\"}}:::c"),
            _ => format!("n{id}"),
        }
    };
    for _ in 0..rng.below(if many_lines { 60 } else { 10 }) + 1 {
        code.push_str(rng.pick(&["", "  ", "\t"]));
        if rng.below(12) == 0 {
            code.push_str(rng.pick(&[
                "%% 주석 \"",
                "style n1 fill:#f;stroke:#3",
                "classDef c fill:#f",
                "click n1 \"x;y\"",
            ]));
        } else {
            code.push_str(&node(rng));
            for _ in 0..rng.below(4) {
                code.push_str(rng.pick(&["-->", " --> ", " --- ", "-.->", " <--> "]));
                if rng.below(3) == 0 {
                    code.push_str(&format!("|\"{}\"|", text(rng)));
                }
                code.push_str(&node(rng));
            }
        }
        code.push_str(rng.pick(&["\n", "\n", "\r\n", ";\n", "\n\n"]));
    }
    if rng.below(2) == 0 {
        for _ in 0..rng.below(3) + 1 {
            let at: Vec<char> = code.chars().collect();
            let (i, j) = (rng.below(at.len()), rng.below(at.len()));
            let start: String = at[..i].iter().collect();
            code = match rng.below(4) {
                0 => start,
                1 => start + &at[(i + 1).min(at.len())..].iter().collect::<String>(),
                2 => start + &at[j..].iter().collect::<String>(),
                _ => start + rng.pick(&PIECES) + &at[i..].iter().collect::<String>(),
            };
        }
    }
    code
}

/// The flowchart written out again, each node and edge on its line.
fn written(f: &Flow) -> String {
    let quoted = |t: &str| format!("\"{}\"", t.replace('"', "#quot;").replace('\n', "<br/>"));
    let mut out = String::from(if f.direction == Direction::Down { "flowchart TD\n" } else { "flowchart LR\n" });
    for n in &f.nodes {
        let t = quoted(&n.text);
        out += &match n.shape {
            Shape::Rect => format!("{}[{t}]\n", n.id),
            Shape::Round => format!("{}({t})\n", n.id),
            Shape::Diamond => format!("{}{{{t}}}\n", n.id),
        };
    }
    for e in &f.edges {
        let mark = match (e.kind.points_from(), e.kind.points_to(), e.kind.is_dotted()) {
            (true, true, false) => "<-->",
            (false, true, false) => "-->",
            (false, true, true) => "-.->",
            (false, false, false) => "---",
            other => panic!("{other:?}"),
        };
        let text = e.text.as_ref().map_or(String::new(), |t| format!("|{}|", quoted(t)));
        out += &format!("{} {mark}{text} {}\n", f.nodes[e.from].id, f.nodes[e.to].id);
    }
    out
}

/// M2.
fn nothing_panics(seed: u64, times: usize) {
    let mut rng = Rng(seed);
    let (mut drawn, mut refused) = (0, 0);
    for _ in 0..times {
        let code = random_source(&mut rng);
        match read_all(&code) {
            Ok(f) => {
                drawn += 1;
                assert!((1..=MAX_NODES).contains(&f.nodes.len()) && f.edges.len() <= MAX_EDGES, "{code}");
                for (i, n) in f.nodes.iter().enumerate() {
                    assert!(f.nodes[..i].iter().all(|o| o.id != n.id) && !RESERVED.contains(&n.id.as_str()), "{code}");
                }
                for t in f.nodes.iter().map(|n| &n.text).chain(f.edges.iter().filter_map(|e| e.text.as_ref())) {
                    assert!(!t.trim().is_empty() && !t.contains(|c| c != '\n' && is_hidden(c)), "{code}");
                }
                // Nothing got lost or changed places: written out, it reads the same. Not so with
                // a hidden character inside of `#quot;`, which is a quote only without it, or with a
                // backtick that comes first once the line break before it is gone.
                let texts = f.nodes.iter().map(|n| &n.text).chain(f.edges.iter().filter_map(|e| e.text.as_ref()));
                if !code.contains('\u{202e}') && !texts.into_iter().any(|t| t.starts_with('`')) {
                    let again = Flow { ignored: false, ..f };
                    assert_eq!(read_all(&written(&again)), Ok(again), "{code}");
                }
            }
            Err(e) => {
                refused += 1;
                let said = e.to_string();
                assert!(!said.contains(is_hidden) && said.chars().count() < 260, "{said}");
                assert!(e.line.is_none_or(|l| (1..=code.split('\n').count()).contains(&l)), "{e:?} in {code}");
            }
        }
    }
    println!("{drawn} drawn, {refused} refused");
    assert!(drawn > times / 5 && refused > times / 5, "both kinds are tried: {drawn}, {refused}");
}

#[test]
fn ten_thousand_random_blocks_do_no_harm() {
    nothing_panics(5, 10_000);
}

/// Before a release (spec 8), like the chart's.
#[test]
#[ignore]
fn a_hundred_thousand_random_blocks_do_no_harm() {
    nothing_panics(6, 100_000);
}

/// A block as long and as full as the limits allow is read in 5 ms, and so is one line of only
/// what is looked through again and again.
#[test]
#[ignore]
fn the_fullest_block_is_read_in_time() {
    let mut full = String::from("flowchart TD\n");
    (0..MAX_NODES).for_each(|i| full += &format!("n{i}[\"{}\"]\n", "가".repeat(80)));
    (0..MAX_EDGES).for_each(|i| full += &format!("n{} -->|\"{}\"| n{}\n", i % 40, "나".repeat(14), i * 7 % 40));
    assert!(full.len() > 14_000 && full.len() <= 16_384, "{}", full.len());
    full += &"\n".repeat(16_384 - full.len());
    assert_eq!(flow(&full).edges.len(), MAX_EDGES);
    let styles = with_head(&format!("a\nstyle a {}", "a:b;".repeat(4_085)));
    let many = with_head(&"a;".repeat(8_180));
    let open = with_head(&format!("a[{}", "<".repeat(16_000)));
    for (what, code) in [("full", &full), ("one long style", &styles), ("statements", &many), ("never closed", &open)] {
        let mut times: Vec<_> = (0..200)
            .map(|_| {
                let start = std::time::Instant::now();
                std::hint::black_box(read_all(code)).ok();
                start.elapsed()
            })
            .collect();
        times.sort();
        println!("{what}: {:?} in the middle, {:?} at worst", times[100], times[199]);
        assert!(times[100] < std::time::Duration::from_millis(5), "{what}: {:?}", times[100]);
    }
}
