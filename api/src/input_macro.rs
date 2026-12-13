//! 入力の macro: /api/macro の書式の解析と、/api/press・/api/stick の入力から組む macro。
//!
//! macro は LOOP と HOLD を展開せずに持ち、controller が実行を始めるときに [`Macro::steps`] で展開する。展開してから
//! 積むと、実行を待つ macro が展開した大きさのまま溜まる。

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// 1 行の秒数の上限。長い押下や待ちは LOOP で組ませる
pub const MAX_STEP_SECONDS: f64 = 60.0;
/// LOOP と HOLD を展開した後の行数の上限。controller は macro を始める周期の中で展開し、その間 report の送信が止まる。
/// 止まる時間は行数とともに増えるので、上限を置く
pub const MAX_STEPS: u64 = 10_000;
/// controller が 1 秒に入力を進める周期の数
pub const CYCLES_PER_SECOND: u32 = 132;
/// macro の文字数 (Unicode の code point の数) の上限
pub const MAX_MACRO_LENGTH: usize = 65_536;

/// 誤りの応答に写す語の長さの上限。正しい入力 (最長 16 文字) より十分長いものは切り、macro を長く写さない
const MAX_ECHOED_TOKEN: usize = 32;
/// 再帰で解析・展開するので、入れ子の深さに上限を置く。実際の macro は 2〜3 段で足りる
const MAX_NESTING: usize = 16;
/// HOLD の本体の前後に入れる、押さえた入力だけの行の秒数
const HOLD_EDGE_SECONDS: f64 = 0.05;
/// 入力で終わる macro の後に挟む、離した状態の秒数。controller は macro の最後の行を終えた次の周期で次の macro を始める
/// ので、続けて積んだ同じ入力が 1 回の長押しにつながらないようにする
const RELEASE_SECONDS: f64 = 0.05;

/// ボタン。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum Button {
    A,
    B,
    X,
    Y,
    L,
    R,
    Zl,
    Zr,
    Plus,
    Minus,
    Home,
    Capture,
    L3,
    R3,
    Up,
    Down,
    Left,
    Right,
}

impl Button {
    pub const ALL: [Self; 18] = [
        Self::A,
        Self::B,
        Self::X,
        Self::Y,
        Self::L,
        Self::R,
        Self::Zl,
        Self::Zr,
        Self::Plus,
        Self::Minus,
        Self::Home,
        Self::Capture,
        Self::L3,
        Self::R3,
        Self::Up,
        Self::Down,
        Self::Left,
        Self::Right,
    ];

    /// macro に書く名前。
    pub fn macro_name(self) -> &'static str {
        match self {
            Self::A => "A",
            Self::B => "B",
            Self::X => "X",
            Self::Y => "Y",
            Self::L => "L",
            Self::R => "R",
            Self::Zl => "ZL",
            Self::Zr => "ZR",
            Self::Plus => "PLUS",
            Self::Minus => "MINUS",
            Self::Home => "HOME",
            Self::Capture => "CAPTURE",
            Self::L3 => "L_STICK_PRESS",
            Self::R3 => "R_STICK_PRESS",
            Self::Up => "DPAD_UP",
            Self::Down => "DPAD_DOWN",
            Self::Left => "DPAD_LEFT",
            Self::Right => "DPAD_RIGHT",
        }
    }

    fn from_macro_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|button| button.macro_name() == name)
    }
}

/// スティック。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum Stick {
    Left,
    Right,
}

impl Stick {
    /// macro に書く名前 (`@` の前)。
    pub fn macro_name(self) -> &'static str {
        match self {
            Self::Left => "L_STICK",
            Self::Right => "R_STICK",
        }
    }
}

/// 1 行に同時に入れる入力の 1 つ。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Input {
    Button(Button),
    /// スティックを (x, y) (-100〜100、右・上が正) に倒す
    Stick {
        stick: Stick,
        x: i8,
        y: i8,
    },
}

impl fmt::Display for Input {
    /// macro に書く形 (`A`、`L_STICK@+100-050`)。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Button(button) => formatter.write_str(button.macro_name()),
            Self::Stick { stick, x, y } => write!(formatter, "{}@{x:+04}{y:+04}", stick.macro_name()),
        }
    }
}

/// 同じボタンを重ねず、スティックごとに 1 つの値を持つ、1 行の入力。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Inputs(BTreeMap<InputKey, Input>);

/// 1 行に 1 つだけ入る入力の単位。ボタンは名前ごと、スティックは左右ごと
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum InputKey {
    Button(Button),
    Stick(Stick),
}

impl Inputs {
    /// `input` を足す。同じスティックは後に足した値を使う。
    fn insert(&mut self, input: Input) {
        let key = match input {
            Input::Button(button) => InputKey::Button(button),
            Input::Stick { stick, .. } => InputKey::Stick(stick),
        };
        self.0.insert(key, input);
    }

    /// `self` に `inner` を重ねた入力。同じスティックは `inner` の値を使う。
    fn merged(&self, inner: &Self) -> Self {
        let mut merged = self.clone();
        merged.0.extend(inner.0.iter().map(|(key, input)| (*key, *input)));
        merged
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = &Input> {
        self.0.values()
    }
}

impl FromIterator<Input> for Inputs {
    fn from_iter<I: IntoIterator<Item = Input>>(iter: I) -> Self {
        let mut inputs = Self::default();
        for input in iter {
            inputs.insert(input);
        }
        inputs
    }
}

/// 展開した macro の 1 行: 同時に入れる入力と、それを続ける秒数。
#[derive(Clone, Debug, PartialEq)]
pub struct Step {
    pub inputs: Inputs,
    pub seconds: f64,
}

impl Step {
    /// controller が実行し終えるまでの周期の数の見込み。controller は行を始めた周期から周期ごとに経過を見て、秒数を
    /// 超えたのを見た次の周期で次の行 (次の macro) を始める。0 秒の行は始めた周期で超える。経過は周期の中で読むので、
    /// 秒数が周期の倍数に近いと 1 周期早く超えることがあり、多い方で数える。周期が揺れると 1 行につき 1 周期まで長く
    /// かかりうるが、見込みは完了の報告のたびに正すので、多めには数えない
    fn cycles(seconds: f64) -> u64 {
        if seconds == 0.0 {
            return 1;
        }
        // 秒数は 60 以下なので、周期の数は u64 に収まる
        #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let cycles = (seconds * f64::from(CYCLES_PER_SECOND)).floor() as u64;
        cycles + 2
    }
}

#[derive(Clone, Debug)]
enum Node {
    Step(Step),
    Loop { times: u32, body: Vec<Node> },
    Hold { inputs: Inputs, body: Vec<Node> },
}

/// 実行する入力。展開した行数は 1〜[`MAX_STEPS`]。
#[derive(Clone, Debug)]
pub struct Macro {
    nodes: Vec<Node>,
    cycles: u64,
}

impl Macro {
    /// 展開した行。HOLD は本体の前後に押さえた入力だけの行を入れ、本体の各行に押さえた入力を重ねる (同じスティックは本体の
    /// 値を使う)。
    pub fn steps(&self) -> Vec<Step> {
        let mut steps = Vec::new();
        expand(&self.nodes, &Inputs::default(), &mut steps);
        steps
    }

    /// controller が実行し終えるまでの周期の数の見込み。
    pub fn cycles(&self) -> u64 {
        self.cycles
    }

    fn from_nodes(nodes: Vec<Node>) -> Self {
        let cycles = count_cycles(&nodes);
        Self { nodes, cycles }
    }

    /// `buttons` を同時に `seconds` 秒押して離す macro。
    pub fn press(buttons: &[Button], seconds: f64) -> Self {
        let inputs = buttons.iter().map(|button| Input::Button(*button)).collect();
        Self::input_then_release(inputs, seconds)
    }

    /// `stick` を (x, y) (-100〜100、右・上が正) に `seconds` 秒倒して戻す macro。
    pub fn stick(stick: Stick, x: i8, y: i8, seconds: f64) -> Self {
        Self::input_then_release(Inputs::from_iter([Input::Stick { stick, x, y }]), seconds)
    }

    /// 入力を離したまま待つ macro。押していた入力と次の入力の間に、離した状態を挟む。
    pub fn release() -> Self {
        Self::from_nodes(vec![release_step()])
    }

    fn input_then_release(inputs: Inputs, seconds: f64) -> Self {
        Self::from_nodes(vec![Node::Step(Step { inputs, seconds }), release_step()])
    }

    /// /api/macro の書式の macro を検査して組む。展開した最後の行が入力を押していれば、離す行を足す。
    ///
    /// # Errors
    ///
    /// 書式に合わない行がある、展開後の行数が 0、または離す行を足した後の行数が [`MAX_STEPS`] を超える。
    pub fn parse(source: &str) -> Result<Self, InvalidMacroError> {
        let lines = logical_lines(source)?;
        let (mut nodes, _) = parse_block(&lines, 0, 0)?;
        if count_steps(&nodes) == 0 {
            return Err(InvalidMacroError("macro expands to no steps".to_owned()));
        }
        if ends_with_input(&nodes) {
            nodes.push(release_step());
        }
        if count_steps(&nodes) > MAX_STEPS {
            return Err(InvalidMacroError(format!(
                "macro expands to more than {MAX_STEPS} steps"
            )));
        }
        Ok(Self::from_nodes(prune(nodes)))
    }
}

fn release_step() -> Node {
    Node::Step(Step {
        inputs: Inputs::default(),
        seconds: RELEASE_SECONDS,
    })
}

/// macro が書式に合わない。message は、行に原因があれば `line <番号>: ` で始まる。
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct InvalidMacroError(String);

struct Line<'a> {
    number: usize,
    depth: usize,
    tokens: Vec<&'a str>,
}

/// LF のほかに改行として扱われうる文字。コメントの中にあると、後ろが別の行に見えたまま捨てられるので、どの行でも拒否する
fn is_line_break(character: char) -> bool {
    matches!(
        character,
        '\r' | '\x0b' | '\x0c' | '\x1c'..='\x1e' | '\u{85}' | '\u{2028}' | '\u{2029}'
    )
}

fn logical_lines(source: &str) -> Result<Vec<Line<'_>>, InvalidMacroError> {
    let mut lines = Vec::new();
    // 外側から順に、各段の字下げ。最上位の段は最初の行の字下げ (全体を字下げした macro も受け付ける) で、
    // 1 つ深い段の字下げは、外の段の字下げの後ろに空白かタブを足したもの
    let mut indents: Vec<&str> = Vec::new();
    let mut raw_lines = source.split('\n').peekable();
    let mut number = 0;
    while let Some(raw) = raw_lines.next() {
        number += 1;
        // CR は、続く LF と CRLF になるときだけ改行の一部とする
        let raw = match raw.strip_suffix('\r') {
            Some(line) if raw_lines.peek().is_some() => line,
            _ => raw,
        };
        if let Some(line_break) = raw.chars().find(|character| is_line_break(*character)) {
            return Err(InvalidMacroError(format!(
                "line {number}: unsupported line break {line_break:?}; use LF or CRLF"
            )));
        }
        let line = raw.trim_end_matches([' ', '\t']);
        let content = line.trim_start_matches([' ', '\t']);
        if content.is_empty() || content.starts_with('#') {
            continue;
        }
        if let Some(unsupported) = line
            .chars()
            .find(|character| *character != '\t' && !(' '..='~').contains(character))
        {
            return Err(InvalidMacroError(format!(
                "line {number}: unsupported character {unsupported:?}; \
                 use ASCII text outside comments, and spaces or tabs for indentation"
            )));
        }
        let indent = &line[..line.len() - content.len()];
        match indents.last() {
            Some(last) if indent != *last && indent.starts_with(last) => indents.push(indent),
            None => indents.push(indent),
            Some(_) => {
                let Some(position) = indents.iter().position(|enclosing| *enclosing == indent) else {
                    return Err(InvalidMacroError(format!(
                        "line {number}: indentation does not match any enclosing line"
                    )));
                };
                indents.truncate(position + 1);
            }
        }
        lines.push(Line {
            number,
            depth: indents.len() - 1,
            tokens: content.split_ascii_whitespace().collect(),
        });
    }
    Ok(lines)
}

/// `start` から字下げの深さ `depth` の行をまとめ、node と、次に読む行の位置を返す。
fn parse_block(lines: &[Line<'_>], start: usize, depth: usize) -> Result<(Vec<Node>, usize), InvalidMacroError> {
    let mut nodes = Vec::new();
    let mut i = start;
    while let Some(line) = lines.get(i).filter(|line| line.depth >= depth) {
        if line.depth > depth {
            return Err(InvalidMacroError(format!(
                "line {}: unexpected indentation",
                line.number
            )));
        }
        let (head, rest) = line.tokens.split_first().expect("a line has a token");
        if *head != "LOOP" && *head != "HOLD" {
            nodes.push(Node::Step(parse_step(line)?));
            i += 1;
            continue;
        }
        let times = if *head == "LOOP" {
            match rest {
                [count] if (1..=5).contains(&count.len()) && count.bytes().all(|byte| byte.is_ascii_digit()) => {
                    Some(count.parse::<u32>().expect("up to 5 digits"))
                }
                _ => {
                    return Err(InvalidMacroError(format!(
                        "line {}: expected 'LOOP <count>' with a count of up to 5 digits",
                        line.number
                    )));
                }
            }
        } else {
            None
        };
        if *head == "HOLD" && rest.is_empty() {
            return Err(InvalidMacroError(format!(
                "line {}: expected 'HOLD <inputs>'",
                line.number
            )));
        }
        // 誤りは前の行のものから返すので、本体より先に HOLD の入力を検める
        let hold_inputs = if *head == "HOLD" {
            parse_inputs(rest, line.number)?
        } else {
            Inputs::default()
        };
        if depth >= MAX_NESTING {
            return Err(InvalidMacroError(format!(
                "line {}: blocks are nested more than {MAX_NESTING} levels",
                line.number
            )));
        }
        let (body, next) = parse_block(lines, i + 1, depth + 1)?;
        if body.is_empty() {
            return Err(InvalidMacroError(format!(
                "line {}: {head} needs an indented block on the following lines",
                line.number
            )));
        }
        nodes.push(match times {
            Some(times) => Node::Loop { times, body },
            None => Node::Hold {
                inputs: hold_inputs,
                body,
            },
        });
        i = next;
    }
    Ok((nodes, i))
}

fn parse_step(line: &Line<'_>) -> Result<Step, InvalidMacroError> {
    let (duration, names) = line.tokens.split_last().expect("a line has a token");
    let seconds = parse_seconds(duration).ok_or_else(|| {
        InvalidMacroError(format!(
            "line {}: expected '<inputs> <seconds>s' with up to 3 decimals (e.g. 'A 0.1s'), got {} at the end",
            line.number,
            excerpt(duration)
        ))
    })?;
    if seconds > MAX_STEP_SECONDS {
        return Err(InvalidMacroError(format!(
            "line {}: a step lasts at most {MAX_STEP_SECONDS}s; repeat longer steps with LOOP",
            line.number
        )));
    }
    Ok(Step {
        inputs: parse_inputs(names, line.number)?,
        seconds,
    })
}

/// `<数字>s` か `<数字>.<1〜3 桁>s` の秒数。小数は 3 桁まで: controller が入力を進める周期 (約 7.6 ms) より細かい値は
/// 効かず、桁を許すと展開した macro がその分だけ長くなる。
fn parse_seconds(token: &str) -> Option<f64> {
    let number = token.strip_suffix('s')?;
    let (whole, fraction) = match number.split_once('.') {
        Some((whole, fraction)) => (whole, Some(fraction)),
        None => (number, None),
    };
    let digits = |text: &str| !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
    if !digits(whole) || fraction.is_some_and(|fraction| !digits(fraction) || fraction.len() > 3) {
        return None;
    }
    number.parse().ok()
}

fn parse_inputs(names: &[&str], number: usize) -> Result<Inputs, InvalidMacroError> {
    let mut inputs = Inputs::default();
    for name in names {
        if let Some(button) = Button::from_macro_name(name) {
            inputs.insert(Input::Button(button));
            continue;
        }
        if let Some(input) = parse_stick_input(name) {
            inputs.insert(input);
            continue;
        }
        if name.starts_with("L_STICK@") || name.starts_with("R_STICK@") {
            return Err(InvalidMacroError(format!(
                "line {number}: stick input {} needs x and y as a sign and 3 digits \
                 from -100 to +100 (e.g. 'L_STICK@+100-050')",
                excerpt(name)
            )));
        }
        return Err(InvalidMacroError(format!(
            "line {number}: unknown input {}",
            excerpt(name)
        )));
    }
    Ok(inputs)
}

/// `L_STICK@+100-050` の形のスティックの入力。値は符号付きの 3 桁で、±100 まで。
fn parse_stick_input(name: &str) -> Option<Input> {
    let (stick, position) = name.split_once('@')?;
    let stick = match stick {
        "L_STICK" => Stick::Left,
        "R_STICK" => Stick::Right,
        _ => return None,
    };
    let value = |text: &str| -> Option<i8> {
        let (sign, digits) = text.split_at_checked(1)?;
        if digits.len() != 3 || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        let magnitude: i8 = digits.parse().ok().filter(|magnitude| *magnitude <= 100)?;
        match sign {
            "+" => Some(magnitude),
            "-" => Some(-magnitude),
            _ => None,
        }
    };
    let (x, y) = position.split_at_checked(4)?;
    Some(Input::Stick {
        stick,
        x: value(x)?,
        y: value(y)?,
    })
}

fn excerpt(token: &str) -> String {
    match token.char_indices().nth(MAX_ECHOED_TOKEN) {
        Some((end, _)) => format!("'{}...'", &token[..end]),
        None => format!("'{token}'"),
    }
}

/// 展開後の行数。MAX_STEPS を超えた時点で数えるのをやめ、その時点の値を返す。
fn count_steps(nodes: &[Node]) -> u64 {
    let mut total: u64 = 0;
    for node in nodes {
        // 入れ子の LOOP の回数の積は u64 を超えうるので、上限で止める
        total = total.saturating_add(match node {
            Node::Step(_) => 1,
            Node::Loop { times, body } => u64::from(*times).saturating_mul(count_steps(body)),
            Node::Hold { body, .. } => count_steps(body).saturating_add(2),
        });
        if total > MAX_STEPS {
            break;
        }
    }
    total
}

fn count_cycles(nodes: &[Node]) -> u64 {
    nodes
        .iter()
        .map(|node| match node {
            Node::Step(step) => Step::cycles(step.seconds),
            // 回数 0 の LOOP の本体は、行数の上限を超える大きさでありうるので数えない
            Node::Loop { times: 0, .. } => 0,
            Node::Loop { times, body } => u64::from(*times) * count_cycles(body),
            Node::Hold { body, .. } => count_cycles(body) + 2 * Step::cycles(HOLD_EDGE_SECONDS),
        })
        .sum()
}

/// 展開した最後の行が入力を押しているか。
fn ends_with_input(nodes: &[Node]) -> bool {
    for node in nodes.iter().rev() {
        match node {
            Node::Step(step) => return !step.inputs.is_empty(),
            // 本体の後に、押さえた入力だけの行が入る
            Node::Hold { .. } => return true,
            Node::Loop { times, body } if *times > 0 && count_steps(body) > 0 => {
                return ends_with_input(body);
            }
            Node::Loop { .. } => {}
        }
    }
    false
}

/// 展開しても行にならない LOOP (回数が 0 か、本体が空に展開される) を除く。そうした LOOP の本体は行数の上限を超える大きさ
/// でありうる (行数の上限は展開した後の行に掛かる) ので、展開のたびに辿らないよう、受け付けるときに一度だけ除く。
fn prune(nodes: Vec<Node>) -> Vec<Node> {
    nodes
        .into_iter()
        .filter_map(|node| match node {
            Node::Loop { times, body } => {
                let body = prune(body);
                (times > 0 && !body.is_empty()).then_some(Node::Loop { times, body })
            }
            Node::Hold { inputs, body } => Some(Node::Hold {
                inputs,
                body: prune(body),
            }),
            step @ Node::Step(_) => Some(step),
        })
        .collect()
}

/// `nodes` (空に展開される LOOP を [`prune`] で除いたもの) を展開した行を `steps` に足す。
fn expand(nodes: &[Node], held: &Inputs, steps: &mut Vec<Step>) {
    for node in nodes {
        match node {
            Node::Step(step) => steps.push(Step {
                inputs: held.merged(&step.inputs),
                seconds: step.seconds,
            }),
            Node::Loop { times, body } => {
                for _ in 0..*times {
                    expand(body, held, steps);
                }
            }
            Node::Hold { inputs, body } => {
                let holding = held.merged(inputs);
                let edge = Step {
                    inputs: holding.clone(),
                    seconds: HOLD_EDGE_SECONDS,
                };
                steps.push(edge.clone());
                expand(body, &holding, steps);
                steps.push(edge);
            }
        }
    }
}
