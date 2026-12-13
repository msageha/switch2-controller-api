"""
/api/macro の macro の書式 (README「入力」): 受け付けた macro が、書いたとおりの入力と秒数で実行されること。

実行される行は、nuxbt に届いた入力を、controller の process と同じく nuxbt の parser で展開して確かめる。
"""

import json
import re
from dataclasses import dataclass, replace

import pytest
from hypothesis import event, given, strategies as st

from tests.support import ApiClient, StartConnectedApi, Switches, executed_steps

A = frozenset({"A"})
RELEASED = frozenset()
MAX_LENGTH = 65536


def _nested_loops(depth: int) -> str:
    lines = [" " * level + "LOOP 1" for level in range(depth)]
    return "\n".join([*lines, " " * depth + "A 0.1s"])


@pytest.mark.parametrize(
    ("macro", "steps"),
    [
        ("A B 0.1s", [(frozenset({"A", "B"}), 0.1), (RELEASED, 0.05)]),
        ("0.2s", [(RELEASED, 0.2)]),
        ("5s", [(RELEASED, 5.0)]),
        (
            "L_STICK@+100-050 R_STICK@-003+000 0.5s",
            [
                (frozenset({"L_STICK@+100-050", "R_STICK@-003+000"}), 0.5),
                (RELEASED, 0.05),
            ],
        ),
        (
            "LOOP 2\n  A 0.1s\n  0.2s",
            [(A, 0.1), (RELEASED, 0.2), (A, 0.1), (RELEASED, 0.2)],
        ),
        (
            "LOOP 2\n\tLOOP 2\n\t\tA 0.1s\n\t0.2s",
            [(A, 0.1), (A, 0.1), (RELEASED, 0.2), (A, 0.1), (A, 0.1), (RELEASED, 0.2)],
        ),
        ("LOOP 0\n  A 0.1s\n0.2s", [(RELEASED, 0.2)]),
        (
            "HOLD ZL\n  A 0.1s\n  0.2s",
            [
                (frozenset({"ZL"}), 0.05),
                (frozenset({"ZL", "A"}), 0.1),
                (frozenset({"ZL"}), 0.2),
                (frozenset({"ZL"}), 0.05),
                (RELEASED, 0.05),
            ],
        ),
        (
            "HOLD L_STICK@+100+000\n  L_STICK@-100+000 0.1s",
            [
                (frozenset({"L_STICK@+100+000"}), 0.05),
                (frozenset({"L_STICK@-100+000"}), 0.1),
                (frozenset({"L_STICK@+100+000"}), 0.05),
                (RELEASED, 0.05),
            ],
        ),
        ("# コメント\r\nA 0.1s\r\n0.2s", [(A, 0.1), (RELEASED, 0.2)]),
        ("  A 0.1s\n  0.2s", [(A, 0.1), (RELEASED, 0.2)]),
    ],
)
def test_macro_runs_the_written_inputs_for_the_written_seconds(
    *,
    connected: ApiClient,
    switches: Switches,
    macro: str,
    steps: list[tuple[frozenset[str], float]],
) -> None:
    response = connected.post("/api/macro", json={"macro": macro})
    assert response.status_code == 202
    assert executed_steps(switches.sent[-1]) == steps


@pytest.mark.parametrize(
    "macro",
    [
        # 展開した後の行数は、足した離す行を含めて 10,000 行まで
        "LOOP 9999\n  A 0s",
        # 入れ子は 16 段まで
        pytest.param(_nested_loops(16), id="16 nested blocks"),
        # 65,536 文字まで。JSON で 1 文字を最も長く書いても (surrogate pair の escape)、body の大きさの上限に収まる
        pytest.param(
            "#" + "😀" * (MAX_LENGTH - len("#\nA 0.1s")) + "\nA 0.1s",
            id="65536 characters",
        ),
    ],
)
def test_macro_at_the_limits_is_accepted(*, connected: ApiClient, macro: str) -> None:
    # ASCII 以外の文字を escape して送る (json.dumps の既定)
    response = connected.post(
        "/api/macro",
        content=json.dumps({"macro": macro}),
        headers={"Content-Type": "application/json"},
    )
    assert response.status_code == 202


@pytest.mark.parametrize(
    ("macro", "line"),
    [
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
        pytest.param(_nested_loops(17), 17, id="17 nested blocks"),
    ],
)
def test_macro_with_an_error_in_a_line_returns_422_with_the_line_number(
    *, connected: ApiClient, switches: Switches, macro: str, line: int
) -> None:
    sent_before = len(switches.sent)
    response = connected.post("/api/macro", json={"macro": macro})
    assert response.status_code == 422
    assert f"line {line}" in response.json()["detail"][0]["msg"]
    assert len(switches.sent) == sent_before


@pytest.mark.parametrize(
    "macro",
    [
        pytest.param("", id="empty"),
        "# comment only",
        "LOOP 0\n  A 0.1s",
        # 足した離す行を含めて 10,001 行
        "LOOP 10000\n  A 0s",
        pytest.param("#" * (MAX_LENGTH + 1), id="65537 characters"),
    ],
)
def test_macro_without_steps_or_over_the_limits_returns_422(
    *, connected: ApiClient, macro: str
) -> None:
    assert connected.post("/api/macro", json={"macro": macro}).status_code == 422


# README「入力」の、macro に書く入力の名前
BUTTONS = (
    "A",
    "B",
    "X",
    "Y",
    "L",
    "R",
    "ZL",
    "ZR",
    "PLUS",
    "MINUS",
    "HOME",
    "CAPTURE",
    "L_STICK_PRESS",
    "R_STICK_PRESS",
    "DPAD_UP",
    "DPAD_DOWN",
    "DPAD_LEFT",
    "DPAD_RIGHT",
)
STICKS = ("L_STICK", "R_STICK")
MAX_STEPS = 10_000
MAX_NESTING = 16
HOLD_EDGE_SECONDS = 0.05
RELEASE_SECONDS = 0.05


@dataclass(frozen=True)
class _Step:
    inputs: tuple[str, ...]
    seconds: str


@dataclass(frozen=True)
class _Loop:
    count: int
    body: tuple["_Node", ...]


@dataclass(frozen=True)
class _Hold:
    inputs: tuple[str, ...]
    body: tuple["_Node", ...]


type _Node = _Step | _Loop | _Hold


@dataclass(frozen=True)
class _SourceLine:
    """macro の 1 行。``node`` は、コメントと空の行なら None。"""

    indent: str
    content: str
    node: _Node | None


@st.composite
def _inputs(draw: st.DrawFn, *, min_size: int = 0) -> tuple[str, ...]:
    """1 行に同時に入れる入力。同じボタンや同じスティックを重ねて書いたものも出す。"""
    names = draw(st.lists(st.sampled_from(BUTTONS), max_size=len(BUTTONS) + 2))
    for stick in STICKS:
        tilts = draw(
            st.lists(
                st.tuples(st.integers(-100, 100), st.integers(-100, 100)), max_size=2
            )
        )
        names.extend(f"{stick}@{x:+04d}{y:+04d}" for x, y in tilts)
    if len(names) < min_size:
        names.append(draw(st.sampled_from(BUTTONS)))
    return tuple(draw(st.permutations(names)))


@st.composite
def _seconds(draw: st.DrawFn) -> str:
    """0〜60 秒の、小数 0〜3 桁の秒数。"""
    places = draw(st.integers(0, 3))
    units = draw(st.integers(0, 60 * 10**places))
    if places == 0:
        return f"{units}s"
    return f"{units // 10**places}.{units % 10**places:0{places}d}s"


@st.composite
def _block(draw: st.DrawFn, *, depth: int = 0) -> tuple[_Node, ...]:
    kinds = ["step", "loop", "hold"] if depth < MAX_NESTING else ["step"]
    nodes: list[_Node] = []
    # 入れ子は README の上限の 16 段まで出す。行数が段の数で指数的に増えないよう、深い段は 1 行にする
    for _ in range(draw(st.integers(1, 3 if depth < 3 else 1))):
        match draw(st.sampled_from(kinds)):
            case "step":
                nodes.append(_Step(draw(_inputs()), draw(_seconds())))
            case "loop":
                # 小さい回数と、展開した行数が上限を超えうる大きい回数の両方を出す
                count = draw(st.integers(0, 3) | st.integers(0, 99999))
                nodes.append(_Loop(count, draw(_block(depth=depth + 1))))
            case _:
                nodes.append(
                    _Hold(draw(_inputs(min_size=1)), draw(_block(depth=depth + 1)))
                )
    return tuple(nodes)


# コメントに書ける文字。改行として扱われうる文字と、JSON に書けない surrogate を除く
COMMENT_TEXT = st.text(
    st.characters(
        exclude_characters="\n\r\x0b\x0c\x1c\x1d\x1e\x85\u2028\u2029",
        exclude_categories=["Cs"],
    ),
    max_size=20,
)


# 1 段深くするときに足す字下げ
INDENT_UNITS = st.sampled_from([" ", "  ", "    ", "\t", " \t"])
# 語の間の区切りと、行末に付ける空白・タブ
SEPARATORS = st.text(" \t", min_size=1, max_size=3)
TRAILING_BLANKS = st.text(" \t", max_size=2)


@st.composite
def _source_lines(draw: st.DrawFn, *, nodes: tuple[_Node, ...]) -> list[_SourceLine]:
    """
    ``nodes`` を書いた行。

    段ごとに字下げ (空白かタブ) を選び、語の間と行末の空白・タブを変え、行の間にコメント (字下げしたものを含む) と空の行を
    挟む。
    """
    lines: list[_SourceLine] = []

    def words(*tokens: str) -> str:
        text = tokens[0]
        for token in tokens[1:]:
            text += draw(SEPARATORS) + token
        return text + draw(TRAILING_BLANKS)

    def write(block: tuple[_Node, ...], *, indent: str) -> None:
        for node in block:
            match draw(st.sampled_from(["", "comment", "blank"])):
                case "comment":
                    comment_indent = draw(st.text(" \t", max_size=4))
                    lines.append(
                        _SourceLine(comment_indent, "#" + draw(COMMENT_TEXT), None)
                    )
                case "blank":
                    lines.append(
                        _SourceLine(draw(st.text(" \t", max_size=4)), "", None)
                    )
            match node:
                case _Step(inputs=inputs, seconds=seconds):
                    lines.append(_SourceLine(indent, words(*inputs, seconds), node))
                case _Loop(count=count, body=body):
                    lines.append(_SourceLine(indent, words("LOOP", str(count)), node))
                    write(body, indent=indent + draw(INDENT_UNITS))
                case _Hold(inputs=inputs, body=body):
                    lines.append(_SourceLine(indent, words("HOLD", *inputs), node))
                    write(body, indent=indent + draw(INDENT_UNITS))

    write(nodes, indent=draw(st.sampled_from(["", "  ", "\t"])))
    return lines


@st.composite
def _join(draw: st.DrawFn, *, lines: list[_SourceLine]) -> str:
    """行を LF か CRLF でつなぐ (行ごとに選ぶ)。最後の行の後にも改行を付けうる。"""
    text = ""
    for i, line in enumerate(lines):
        if i:
            text += draw(st.sampled_from(["\n", "\r\n"]))
        text += line.indent + line.content
    return text + draw(st.sampled_from(["", "\n", "\r\n"]))


def _count_steps(nodes: tuple[_Node, ...]) -> int:
    total = 0
    for node in nodes:
        match node:
            case _Step():
                total += 1
            case _Loop(count=count, body=body):
                total += count * _count_steps(body)
            case _Hold(body=body):
                total += _count_steps(body) + 2
    return total


def _walk(nodes: tuple[_Node, ...]) -> list[_Node]:
    """入れ子の内側を含めた node。"""
    walked: list[_Node] = []
    for node in nodes:
        walked.append(node)
        if not isinstance(node, _Step):
            walked.extend(_walk(node.body))
    return walked


def _expand(
    nodes: tuple[_Node, ...], *, held: dict[str, str]
) -> list[tuple[frozenset[str], float]]:
    """README「入力」の規則で展開した行。``held`` は、外の HOLD が押さえている入力 (スティックは名前ごとに 1 つ)。"""
    steps: list[tuple[frozenset[str], float]] = []
    for node in nodes:
        match node:
            case _Step(inputs=inputs, seconds=seconds):
                pressed = held | {_input_key(name): name for name in inputs}
                steps.append(
                    (frozenset(pressed.values()), float(seconds.removesuffix("s")))
                )
            case _Loop(count=count, body=body) if count:
                # 回数 0 の LOOP は行を足さない。その本体は行数の上限を超える大きさでありうるので展開しない
                steps.extend(_expand(body, held=held) * count)
            case _Hold(inputs=inputs, body=body):
                holding = held | {_input_key(name): name for name in inputs}
                edge = (frozenset(holding.values()), HOLD_EDGE_SECONDS)
                steps.extend([edge, *_expand(body, held=holding), edge])
    return steps


def _input_key(name: str) -> str:
    """同じスティックの入力が同じ key になる、入力の名前。"""
    return name.split("@", 1)[0]


@given(data=st.data())
def test_any_well_formed_macro_runs_the_inputs_it_expands_to(
    *, start_connected_api: StartConnectedApi, data: st.DataObject
) -> None:
    nodes = data.draw(_block())
    source = data.draw(_join(lines=data.draw(_source_lines(nodes=nodes))))
    steps = _count_steps(nodes)
    expected = _expand(nodes, held={}) if steps <= MAX_STEPS else []
    if expected and expected[-1][0]:
        expected.append((frozenset(), RELEASE_SECONDS))
    with start_connected_api() as (client, switches):
        response = client.post("/api/macro", json={"macro": source})
        if steps == 0:
            event("no steps")
            assert response.status_code == 422
            assert switches.sent == []
        elif steps > MAX_STEPS or len(expected) > MAX_STEPS:
            event("over the step limit")
            assert response.status_code == 422
            assert switches.sent == []
        else:
            event("accepted")
            assert response.status_code == 202
            assert executed_steps(*switches.sent) == expected


# 書式の誤りの種類と、その誤りを作れる行
DEFECT_TARGETS: dict[str, type[_Node]] = {
    "LOOP count": _Loop,
    "HOLD inputs": _Hold,
    "input": _Step,
    "seconds": _Step,
    "stick": _Step,
    "character": _Step,
    "comment": _Step,
}


@st.composite
def _defective_line(draw: st.DrawFn, *, line: _SourceLine, kind: str) -> str:
    """``line`` を、``kind`` の誤りで README「入力」の書式に合わない行に書き換えた内容 (字下げを除く)。"""
    match kind, line.node:
        case "LOOP count", _:
            content = "LOOP" + draw(
                st.sampled_from(["", " 1 2", " -1", " x"])
                | st.integers(100_000, 10**7).map(lambda count: f" {count}")
            )
        case "HOLD inputs", _Hold(inputs=inputs):
            name = draw(st.none() | _unknown_input())
            content = "HOLD" if name is None else " ".join(("HOLD", *inputs, name))
        case "input", _Step(inputs=inputs, seconds=seconds):
            content = " ".join((*inputs, draw(_unknown_input()), seconds))
        case "seconds", _Step(inputs=inputs):
            content = " ".join((*inputs, draw(_invalid_seconds())))
        case "stick", _Step(inputs=inputs, seconds=seconds):
            content = " ".join((*inputs, draw(_invalid_stick()), seconds))
        case "character", _:
            at = draw(st.integers(0, len(line.content)))
            content = (
                line.content[:at] + draw(_unsupported_character()) + line.content[at:]
            )
        case _:
            content = f"{line.content} # comment"
    return content


def _unknown_input() -> st.SearchStrategy[str]:
    # 入力の名前は数字を含まないので、数字を含む語は必ず未知の名前になる
    containing_digit = st.from_regex(r"[A-Z_]{0,6}[0-9][A-Z0-9_]{0,5}", fullmatch=True)
    return (
        st.sampled_from(["START", "SELECT", "a", "DPAD", "L_STICK", "ZLR"])
        | containing_digit
    )


def _invalid_seconds() -> st.SearchStrategy[str]:
    over_60 = st.integers(60_001, 999_999).map(
        lambda ms: f"{ms // 1000}.{ms % 1000:03d}s"
    )
    four_or_more_places = st.tuples(
        st.integers(0, 60), st.from_regex(r"[0-9]{4,6}", fullmatch=True)
    ).map(lambda parts: f"{parts[0]}.{parts[1]}s")
    without_unit = _seconds().map(lambda seconds: seconds.removesuffix("s"))
    return over_60 | four_or_more_places | without_unit


@st.composite
def _invalid_stick(draw: st.DrawFn) -> str:
    """値が ±100 を超えるか、符号付きの 3 桁で書いていないスティックの入力。"""
    stick = draw(st.sampled_from(STICKS))
    if draw(st.booleans()):
        return f"{stick}@+{draw(st.integers(0, 99)):02d}+000"
    beyond_100 = draw(st.integers(101, 999) | st.integers(-999, -101))
    x, y = draw(st.permutations([beyond_100, draw(st.integers(-100, 100))]))
    return f"{stick}@{x:+04d}{y:+04d}"


def _unsupported_character() -> st.SearchStrategy[str]:
    """コメントでない行に書けない文字 (タブ以外の制御文字と、ASCII 以外)。CR は続く LF と CRLF になりうるので除く。"""
    return st.characters(
        max_codepoint=0x1F, exclude_characters="\t\n\r"
    ) | st.characters(min_codepoint=0x7F, exclude_categories=["Cs"])


@pytest.mark.parametrize("kind", DEFECT_TARGETS)
@given(data=st.data())
def test_macro_with_one_defective_line_returns_422_with_its_line_number(
    *, start_connected_api: StartConnectedApi, data: st.DataObject, kind: str
) -> None:
    nodes = data.draw(_block())
    target = DEFECT_TARGETS[kind]
    # 誤りを作れる種類の行が無い macro には、その種類の行を足す (入力と秒数の行は、どの macro にもある)
    if not any(isinstance(node, target) for node in _walk(nodes)):
        body = data.draw(_block(depth=1))
        added = (
            _Loop(data.draw(st.integers(0, 3)), body)
            if target is _Loop
            else _Hold(data.draw(_inputs(min_size=1)), body)
        )
        nodes = (*nodes, added)
    lines = data.draw(_source_lines(nodes=nodes))
    defective = data.draw(
        st.sampled_from(
            [i for i, line in enumerate(lines) if isinstance(line.node, target)]
        )
    )
    content = data.draw(_defective_line(line=lines[defective], kind=kind))
    lines[defective] = replace(lines[defective], content=content)
    source = data.draw(_join(lines=lines))
    with start_connected_api() as (client, switches):
        response = client.post("/api/macro", json={"macro": source})
        assert response.status_code == 422
        assert re.search(
            rf"\bline {defective + 1}\b", response.json()["detail"][0]["msg"]
        )
        assert switches.sent == []
