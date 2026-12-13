//! /api/macro の macro の書式 (README「入力」): 受け付けた macro が、書いたとおりの入力と秒数で実行されること。

mod support;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use axum::body::Body;
use axum::http::StatusCode;
use proptest::prelude::*;
use serde_json::json;
use support::{
    BUTTON_INPUTS, ExecutedStep, STICK_INPUTS, TestApi, executed_steps, pressed, released, with_connected_api,
};

const MAX_LENGTH: usize = 65_536;
const MAX_STEPS: usize = 10_000;
const MAX_NESTING: usize = 16;
const HOLD_EDGE_SECONDS: f64 = 0.05;
const RELEASE_SECONDS: f64 = 0.05;

fn nested_loops(depth: usize) -> String {
    let mut lines: Vec<String> = (0..depth).map(|level| format!("{}LOOP 1", " ".repeat(level))).collect();
    lines.push(format!("{}A 0.1s", " ".repeat(depth)));
    lines.join("\n")
}

/// ASCII 以外の文字を `\uXXXX` で書いた JSON の文字列。
fn json_with_escapes(macro_source: &str) -> String {
    let mut text = String::from(r#"{"macro": ""#);
    for character in macro_source.chars() {
        match character {
            '\n' => text.push_str("\\n"),
            '"' => text.push_str("\\\""),
            '\\' => text.push_str("\\\\"),
            ' '..='~' => text.push(character),
            _ => {
                let mut units = [0; 2];
                for unit in character.encode_utf16(&mut units) {
                    let _ = write!(text, "\\u{unit:04x}");
                }
            }
        }
    }
    text.push_str("\"}");
    text
}

#[test]
fn macro_runs_the_written_inputs_for_the_written_seconds() {
    let a = || pressed(&["A"], 0.1);
    let cases: Vec<(&str, Vec<ExecutedStep>)> = vec![
        ("A B 0.1s", vec![pressed(&["A", "B"], 0.1), released(0.05)]),
        ("0.2s", vec![released(0.2)]),
        ("5s", vec![released(5.0)]),
        (
            "L_STICK@+100-050 R_STICK@-003+000 0.5s",
            vec![pressed(&["L_STICK@+100-050", "R_STICK@-003+000"], 0.5), released(0.05)],
        ),
        ("LOOP 2\n  A 0.1s\n  0.2s", vec![a(), released(0.2), a(), released(0.2)]),
        (
            "LOOP 2\n\tLOOP 2\n\t\tA 0.1s\n\t0.2s",
            vec![a(), a(), released(0.2), a(), a(), released(0.2)],
        ),
        ("LOOP 0\n  A 0.1s\n0.2s", vec![released(0.2)]),
        (
            "HOLD ZL\n  A 0.1s\n  0.2s",
            vec![
                pressed(&["ZL"], 0.05),
                pressed(&["ZL", "A"], 0.1),
                pressed(&["ZL"], 0.2),
                pressed(&["ZL"], 0.05),
                released(0.05),
            ],
        ),
        (
            "HOLD L_STICK@+100+000\n  L_STICK@-100+000 0.1s",
            vec![
                pressed(&["L_STICK@+100+000"], 0.05),
                pressed(&["L_STICK@-100+000"], 0.1),
                pressed(&["L_STICK@+100+000"], 0.05),
                released(0.05),
            ],
        ),
        ("# コメント\r\nA 0.1s\r\n0.2s", vec![a(), released(0.2)]),
        ("  A 0.1s\n  0.2s", vec![a(), released(0.2)]),
    ];
    for (source, steps) in cases {
        let api = TestApi::new();
        let client = api.start_connected();
        let response = client.post_json("/api/macro", &json!({"macro": source}));
        assert_eq!(response.status, StatusCode::ACCEPTED, "{source:?}");
        assert_eq!(executed_steps(&api.switches.sent()), steps, "{source:?}");
    }
}

#[test]
fn macro_at_the_limits_is_accepted() {
    let longest = format!("#{}\nA 0.1s", "😀".repeat(MAX_LENGTH - "#\nA 0.1s".len()));
    // 展開した後の行数は、足した離す行を含めて 10,000 行まで。入れ子は 16 段まで。65,536 文字まで (JSON で 1 文字を最も長く
    // 書いても (surrogate pair の escape)、body の大きさの上限に収まる)
    for source in ["LOOP 9999\n  A 0s".to_owned(), nested_loops(16), longest] {
        let api = TestApi::new();
        let client = api.start_connected();
        let response = client.post_with(
            "/api/macro",
            &[("content-type", "application/json")],
            Body::from(json_with_escapes(&source)),
        );
        assert_eq!(
            response.status,
            StatusCode::ACCEPTED,
            "{}",
            &source[..source.len().min(40)]
        );
    }
}

#[test]
fn macro_with_an_error_in_a_line_returns_422_with_the_line_number() {
    let api = TestApi::new();
    let client = api.start_connected();
    let nested = nested_loops(17);
    let cases = [
        ("A 0.1s\nSTART 0.1s", 2),
        ("A 60.001s", 1),
        ("A 0.1234s", 1),
        ("L_STICK@+101+000 0.1s", 1),
        ("L_STICK@+50+000 0.1s", 1),
        ("LOOP 100000\n  A 0.1s", 1),
        ("HOLD A", 1),
        ("A 0.1s\n  B 0.1s", 2),
        ("LOOP 2\n    A 0.1s\n  B 0.1s", 3),
        ("A 0.1s\rB 0.1s", 1),
        ("A 0.1s\nあ 0.1s", 2),
        ("A 0.1s # 押す", 1),
        (nested.as_str(), 17),
    ];
    for (source, line) in cases {
        let sent_before = api.switches.sent().len();
        let response = client.post_json("/api/macro", &json!({"macro": source}));
        assert_eq!(response.status, StatusCode::UNPROCESSABLE_ENTITY, "{source:?}");
        let message = response.json()["detail"][0]["msg"]
            .as_str()
            .expect("a message")
            .to_owned();
        assert!(message.contains(&format!("line {line}")), "{source:?}: {message}");
        assert_eq!(api.switches.sent().len(), sent_before);
    }
}

#[test]
fn macro_without_steps_or_over_the_limits_returns_422() {
    let api = TestApi::new();
    let client = api.start_connected();
    // 足した離す行を含めて 10,001 行の macro と、65,537 文字の macro を含む
    for source in [
        String::new(),
        "# comment only".to_owned(),
        "LOOP 0\n  A 0.1s".to_owned(),
        "LOOP 10000\n  A 0s".to_owned(),
        "#".repeat(MAX_LENGTH + 1),
    ] {
        let response = client.post_json("/api/macro", &json!({"macro": source}));
        assert_eq!(
            response.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{}",
            &source[..source.len().min(40)]
        );
    }
}

/// 生成する macro の構造。
#[derive(Clone, Debug)]
enum Node {
    Step { inputs: Vec<String>, seconds: String },
    Loop { count: u32, body: Vec<Node> },
    Hold { inputs: Vec<String>, body: Vec<Node> },
}

/// macro の 1 行。`node` は、コメントと空の行なら None。
#[derive(Clone, Debug)]
struct SourceLine {
    indent: String,
    content: String,
    node: Option<Node>,
}

fn buttons() -> Vec<&'static str> {
    BUTTON_INPUTS.iter().map(|(_, name)| *name).collect()
}

fn sticks() -> Vec<&'static str> {
    STICK_INPUTS.iter().map(|(_, name)| *name).collect()
}

/// 1 行に同時に入れる入力。同じボタンや同じスティックを重ねて書いたものも出す。
fn inputs(min_size: usize) -> BoxedStrategy<Vec<String>> {
    let names = prop::collection::vec(prop::sample::select(buttons()), 0..=BUTTON_INPUTS.len() + 2);
    let tilts = || prop::collection::vec((-100i32..=100, -100i32..=100), 0..=2);
    (names, tilts(), tilts(), prop::sample::select(buttons()))
        .prop_flat_map(move |(names, left, right, extra)| {
            let mut all: Vec<String> = names.into_iter().map(str::to_owned).collect();
            for (stick, tilts) in sticks().into_iter().zip([left, right]) {
                all.extend(tilts.into_iter().map(|(x, y)| format!("{stick}@{x:+04}{y:+04}")));
            }
            if all.len() < min_size {
                all.push(extra.to_owned());
            }
            Just(all).prop_shuffle()
        })
        .boxed()
}

/// 0〜60 秒の、小数 0〜3 桁の秒数。
fn seconds() -> impl Strategy<Value = String> {
    (0u32..=3).prop_flat_map(|places| {
        let scale = 10u32.pow(places);
        (0..=60 * scale).prop_map(move |units| {
            if places == 0 {
                format!("{units}s")
            } else {
                format!("{}.{:0width$}s", units / scale, units % scale, width = places as usize)
            }
        })
    })
}

fn block(depth: usize) -> BoxedStrategy<Vec<Node>> {
    // 入れ子は README の上限の 16 段まで出す。行数が段の数で指数的に増えないよう、深い段は 1 行にする
    let size = if depth < 3 { 1..=3 } else { 1..=1 };
    prop::collection::vec(node(depth), size).boxed()
}

fn node(depth: usize) -> BoxedStrategy<Node> {
    let step = (inputs(0), seconds()).prop_map(|(inputs, seconds)| Node::Step { inputs, seconds });
    if depth >= MAX_NESTING {
        return step.boxed();
    }
    // 本体の strategy は、選ばれたときに作る (先に作ると、段の数で指数的に増える)
    let body = move || Just(()).prop_flat_map(move |()| block(depth + 1));
    // 小さい回数と、展開した行数が上限を超えうる大きい回数の両方を出す
    let count = prop_oneof![0u32..=3, 0u32..=99_999];
    prop_oneof![
        step,
        (count, body()).prop_map(|(count, body)| Node::Loop { count, body }),
        (inputs(1), body()).prop_map(|(inputs, body)| Node::Hold { inputs, body }),
    ]
    .boxed()
}

/// 書き方の選択 (字下げ・区切り・コメント等) を、生成した byte から順に引く。
struct Choices<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl Choices<'_> {
    fn below(&mut self, count: usize) -> usize {
        let byte = self.bytes[self.at % self.bytes.len()];
        self.at += 1;
        usize::from(byte) % count
    }

    fn pick<T: Clone>(&mut self, items: &[T]) -> T {
        items[self.below(items.len())].clone()
    }

    fn blanks(&mut self, max: usize, min: usize) -> String {
        let length = min + self.below(max - min + 1);
        (0..length).map(|_| self.pick(&[' ', '\t'])).collect()
    }
}

/// コメントに書く文字。改行として扱われうる文字は除く
const COMMENT_CHARACTERS: [char; 12] = [
    'a', ' ', '\t', '#', 'あ', '😀', 'é', '\u{1f}', '\u{7f}', '"', '\\', '\u{a0}',
];
/// 1 段深くするときに足す字下げ
const INDENT_UNITS: [&str; 5] = [" ", "  ", "    ", "\t", " \t"];

/// `nodes` を書いた行。段ごとに字下げ (空白かタブ) を選び、語の間と行末の空白・タブを変え、行の間にコメント (字下げしたものを
/// 含む) と空の行を挟む。
fn source_lines(nodes: &[Node], choices: &mut Choices<'_>) -> Vec<SourceLine> {
    fn words(tokens: &[String], choices: &mut Choices<'_>) -> String {
        let mut text = tokens[0].clone();
        for token in &tokens[1..] {
            text += &choices.blanks(3, 1);
            text += token;
        }
        text + &choices.blanks(2, 0)
    }
    fn write(block: &[Node], indent: &str, lines: &mut Vec<SourceLine>, choices: &mut Choices<'_>) {
        for node in block {
            match choices.below(3) {
                0 => {
                    let comment: String = (0..choices.below(21))
                        .map(|_| choices.pick(&COMMENT_CHARACTERS))
                        .collect();
                    lines.push(SourceLine {
                        indent: choices.blanks(4, 0),
                        content: format!("#{comment}"),
                        node: None,
                    });
                }
                1 => lines.push(SourceLine {
                    indent: choices.blanks(4, 0),
                    content: String::new(),
                    node: None,
                }),
                _ => {}
            }
            let tokens: Vec<String> = match node {
                Node::Step { inputs, seconds } => inputs.iter().cloned().chain([seconds.clone()]).collect(),
                Node::Loop { count, .. } => vec!["LOOP".to_owned(), count.to_string()],
                Node::Hold { inputs, .. } => ["HOLD".to_owned()].into_iter().chain(inputs.iter().cloned()).collect(),
            };
            lines.push(SourceLine {
                indent: indent.to_owned(),
                content: words(&tokens, choices),
                node: Some(node.clone()),
            });
            if let Node::Loop { body, .. } | Node::Hold { body, .. } = node {
                let inner = format!("{indent}{}", choices.pick(&INDENT_UNITS));
                write(body, &inner, lines, choices);
            }
        }
    }
    let mut lines = Vec::new();
    let indent = choices.pick(&["", "  ", "\t"]);
    write(nodes, indent, &mut lines, choices);
    lines
}

/// 行を LF か CRLF でつなぐ (行ごとに選ぶ)。最後の行の後にも改行を付けうる。
fn join(lines: &[SourceLine], choices: &mut Choices<'_>) -> String {
    let mut text = String::new();
    for (i, line) in lines.iter().enumerate() {
        if i > 0 {
            text += choices.pick(&["\n", "\r\n"]);
        }
        text += &line.indent;
        text += &line.content;
    }
    text + choices.pick(&["", "\n", "\r\n"])
}

fn count_steps(nodes: &[Node]) -> usize {
    nodes
        .iter()
        .map(|node| match node {
            Node::Step { .. } => 1,
            Node::Loop { count, body } => (*count as usize).saturating_mul(count_steps(body)),
            Node::Hold { body, .. } => count_steps(body).saturating_add(2),
        })
        .fold(0, usize::saturating_add)
}

/// 同じスティックの入力が同じ key になる、入力の名前。
fn input_key(name: &str) -> &str {
    name.split('@').next().expect("a name")
}

/// README「入力」の規則で展開した行。`held` は、外の HOLD が押さえている入力 (スティックは名前ごとに 1 つ)。
fn expand(nodes: &[Node], held: &BTreeMap<String, String>) -> Vec<ExecutedStep> {
    let mut steps = Vec::new();
    for node in nodes {
        match node {
            Node::Step { inputs, seconds } => {
                let mut pressed = held.clone();
                for name in inputs {
                    pressed.insert(input_key(name).to_owned(), name.clone());
                }
                let seconds: f64 = seconds.strip_suffix('s').expect("seconds").parse().expect("a number");
                steps.push((pressed.into_values().collect::<BTreeSet<_>>(), seconds));
            }
            // 回数 0 の LOOP は行を足さない。その本体は行数の上限を超える大きさでありうるので展開しない
            Node::Loop { count: 0, .. } => {}
            Node::Loop { count, body } => {
                let expanded = expand(body, held);
                for _ in 0..*count {
                    steps.extend(expanded.iter().cloned());
                }
            }
            Node::Hold { inputs, body } => {
                let mut holding = held.clone();
                for name in inputs {
                    holding.insert(input_key(name).to_owned(), name.clone());
                }
                let edge = (holding.values().cloned().collect::<BTreeSet<_>>(), HOLD_EDGE_SECONDS);
                steps.push(edge.clone());
                steps.extend(expand(body, &holding));
                steps.push(edge);
            }
        }
    }
    steps
}

fn walk(nodes: &[Node]) -> Vec<&Node> {
    let mut walked = Vec::new();
    for node in nodes {
        walked.push(node);
        if let Node::Loop { body, .. } | Node::Hold { body, .. } = node {
            walked.extend(walk(body));
        }
    }
    walked
}

/// 書式の誤りの種類
#[derive(Clone, Copy, Debug)]
enum Defect {
    LoopCount,
    HoldInputs,
    Input,
    Seconds,
    Stick,
    Character,
    Comment,
}

impl Defect {
    /// 誤りを作れる行か。
    fn applies_to(self, node: &Node) -> bool {
        match self {
            Self::LoopCount => matches!(node, Node::Loop { .. }),
            Self::HoldInputs => matches!(node, Node::Hold { .. }),
            _ => matches!(node, Node::Step { .. }),
        }
    }
}

/// 入力の名前は数字を含まないので、数字を含む語は必ず未知の名前になる
fn unknown_input(choices: &mut Choices<'_>) -> String {
    match choices.below(7) {
        0..=5 => choices
            .pick(&["START", "SELECT", "a", "DPAD", "L_STICK", "ZLR"])
            .to_owned(),
        _ => format!("{}{}", choices.pick(&["", "A", "X_", "L_STICK"]), choices.below(10)),
    }
}

fn invalid_seconds(choices: &mut Choices<'_>) -> String {
    match choices.below(4) {
        0 => {
            let milliseconds = 60_001 + choices.below(256) * 3_000 + choices.below(256);
            format!("{}.{:03}s", milliseconds / 1000, milliseconds % 1000)
        }
        1 => format!("{}.{}{:03}s", choices.below(61), choices.below(10), choices.below(256)),
        2 => format!("{}.{}", choices.below(61), choices.below(10)),
        _ => format!("-{}.{}s", choices.below(61), choices.below(10)),
    }
}

/// 値が ±100 を超えるか、符号付きの 3 桁で書いていないスティックの入力。
fn invalid_stick(choices: &mut Choices<'_>) -> String {
    let stick = choices.pick(&sticks());
    if choices.below(2) == 0 {
        return format!("{stick}@+{:02}+000", choices.below(100));
    }
    let beyond_100 =
        i64::try_from(101 + choices.below(256) * 3).expect("small") * if choices.below(2) == 0 { 1 } else { -1 };
    let other = i64::try_from(choices.below(201)).expect("small") - 100;
    let (x, y) = if choices.below(2) == 0 {
        (beyond_100, other)
    } else {
        (other, beyond_100)
    };
    format!("{stick}@{x:+04}{y:+04}")
}

/// コメントでない行に書けない文字 (タブ以外の制御文字と、ASCII 以外)。CR は続く LF と CRLF になりうるので除く。
const UNSUPPORTED_CHARACTERS: [char; 8] = ['\u{0}', '\u{1}', '\u{1f}', '\u{7f}', 'あ', '😀', 'é', '\u{a0}'];

/// `line` を、`defect` の誤りで README「入力」の書式に合わない行に書き換えた内容 (字下げを除く)。
fn defective_line(line: &SourceLine, defect: Defect, choices: &mut Choices<'_>) -> String {
    match (defect, line.node.as_ref().expect("a node")) {
        (Defect::LoopCount, _) => {
            let count = choices.pick(&["", " 1 2", " -1", " x", " 100000", " 9999999"]);
            format!("LOOP{count}")
        }
        (Defect::HoldInputs, Node::Hold { inputs, .. }) => {
            if choices.below(2) == 0 {
                "HOLD".to_owned()
            } else {
                format!("HOLD {} {}", inputs.join(" "), unknown_input(choices))
            }
        }
        (Defect::Input, Node::Step { inputs, seconds }) => {
            [inputs.clone(), vec![unknown_input(choices), seconds.clone()]]
                .concat()
                .join(" ")
        }
        (Defect::Seconds, Node::Step { inputs, .. }) => {
            [inputs.clone(), vec![invalid_seconds(choices)]].concat().join(" ")
        }
        (Defect::Stick, Node::Step { inputs, seconds }) => {
            [inputs.clone(), vec![invalid_stick(choices), seconds.clone()]]
                .concat()
                .join(" ")
        }
        (Defect::Character, _) => {
            let mut content: Vec<char> = line.content.chars().collect();
            let at = choices.below(content.len() + 1);
            content.insert(at, choices.pick(&UNSUPPORTED_CHARACTERS));
            content.into_iter().collect()
        }
        _ => format!("{} # comment", line.content),
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(100))]

    #[test]
    fn any_well_formed_macro_runs_the_inputs_it_expands_to(
        nodes in block(0),
        bytes in prop::collection::vec(any::<u8>(), 64..256),
    ) {
        let mut choices = Choices { bytes: &bytes, at: 0 };
        let source = join(&source_lines(&nodes, &mut choices), &mut choices);
        let steps = count_steps(&nodes);
        let mut expected = if steps <= MAX_STEPS { expand(&nodes, &BTreeMap::new()) } else { Vec::new() };
        if expected.last().is_some_and(|(inputs, _)| !inputs.is_empty()) {
            expected.push(released(RELEASE_SECONDS));
        }
        let (status, executed) = with_connected_api(|client, switches| {
            let response = client.post_json("/api/macro", &json!({"macro": source}));
            (response.status, executed_steps(&switches.sent()))
        });
        if steps == 0 || steps > MAX_STEPS || expected.len() > MAX_STEPS {
            prop_assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
            prop_assert!(executed.is_empty());
        } else {
            prop_assert_eq!(status, StatusCode::ACCEPTED);
            prop_assert_eq!(executed, expected);
        }
    }

    #[test]
    fn macro_with_one_defective_line_returns_422_with_its_line_number(
        defect in prop::sample::select(vec![
            Defect::LoopCount, Defect::HoldInputs, Defect::Input, Defect::Seconds, Defect::Stick,
            Defect::Character, Defect::Comment,
        ]),
        nodes in block(0),
        added in block(1),
        count in 0u32..=3,
        held in inputs(1),
        bytes in prop::collection::vec(any::<u8>(), 64..256),
    ) {
        let mut nodes = nodes;
        // 誤りを作れる種類の行が無い macro には、その種類の行を足す (入力と秒数の行は、どの macro にもある)
        if !walk(&nodes).into_iter().any(|node| defect.applies_to(node)) {
            nodes.push(match defect {
                Defect::LoopCount => Node::Loop { count, body: added },
                _ => Node::Hold { inputs: held, body: added },
            });
        }
        let mut choices = Choices { bytes: &bytes, at: 0 };
        let mut lines = source_lines(&nodes, &mut choices);
        let targets: Vec<usize> = lines
            .iter()
            .enumerate()
            .filter(|(_, line)| line.node.as_ref().is_some_and(|node| defect.applies_to(node)))
            .map(|(i, _)| i)
            .collect();
        let defective = choices.pick(&targets);
        lines[defective].content = defective_line(&lines[defective], defect, &mut choices);
        let source = join(&lines, &mut choices);
        let (status, message, executed) = with_connected_api(|client, switches| {
            let response = client.post_json("/api/macro", &json!({"macro": source}));
            let message = response.json()["detail"][0]["msg"].as_str().unwrap_or_default().to_owned();
            (response.status, message, executed_steps(&switches.sent()))
        });
        prop_assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        let line = format!("line {}:", defective + 1);
        prop_assert!(message.contains(&line), "{} does not name {}", message, line);
        prop_assert!(executed.is_empty());
    }
}
