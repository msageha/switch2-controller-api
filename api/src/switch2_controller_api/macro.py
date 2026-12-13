"""
API の入力を、nuxbt に渡す macro の文字列に組む。

/api/macro の macro はここで解析し、nuxbt が書いたとおりに読める形 (LF の改行、半角空白 1 つの区切り、2 空白ずつの字下げ) に
組み直して渡す。nuxbt の解析は改行を LF だけで分け、行の前後は半角空白しか取らず、字下げを次の行から推し量る。
そのため、ほかの書き方 (CRLF、行末のタブ、ずれた字下げ等) を渡すと、controller の process の中で例外になるか別の入力として実行される。
LOOP と HOLD は展開せずに渡し、nuxbt が macro を始めるときに展開させる。展開してから渡すと、実行を待つ macro が展開した
大きさのまま controller の process に溜まる。
"""

import math
import re
from collections.abc import Iterable, Sequence
from decimal import Decimal
from enum import StrEnum
from typing import NamedTuple


class Button(StrEnum):
    A = "a"
    B = "b"
    X = "x"
    Y = "y"
    L = "l"
    R = "r"
    ZL = "zl"
    ZR = "zr"
    PLUS = "plus"
    MINUS = "minus"
    HOME = "home"
    CAPTURE = "capture"
    L3 = "l3"
    R3 = "r3"
    UP = "up"
    DOWN = "down"
    LEFT = "left"
    RIGHT = "right"


class Stick(StrEnum):
    LEFT = "left"
    RIGHT = "right"


_BUTTON_TOKENS = {
    Button.A: "A",
    Button.B: "B",
    Button.X: "X",
    Button.Y: "Y",
    Button.L: "L",
    Button.R: "R",
    Button.ZL: "ZL",
    Button.ZR: "ZR",
    Button.PLUS: "PLUS",
    Button.MINUS: "MINUS",
    Button.HOME: "HOME",
    Button.CAPTURE: "CAPTURE",
    Button.L3: "L_STICK_PRESS",
    Button.R3: "R_STICK_PRESS",
    Button.UP: "DPAD_UP",
    Button.DOWN: "DPAD_DOWN",
    Button.LEFT: "DPAD_LEFT",
    Button.RIGHT: "DPAD_RIGHT",
}
_STICK_TOKENS = {Stick.LEFT: "L_STICK", Stick.RIGHT: "R_STICK"}

# 1 行の秒数の上限。長い押下や待ちは LOOP で組ませる
MAX_STEP_SECONDS = 60
# LOOP と HOLD を展開した後の行数の上限。nuxbt は macro を始める周期の中で展開と全行の解析をし、その間 report の
# 送信が止まる。止まる時間は行数とともに増えるので、上限を置く
MAX_STEPS = 10_000
# 誤りの応答に写す語の長さの上限。正しい入力 (最長 16 文字) より十分長いものは切り、macro を長く写さない
_MAX_ECHOED_TOKEN = 32
# 再帰で解析・展開するので、入れ子の深さに上限を置く。実際の macro は 2〜3 段で足りる
_MAX_NESTING = 16

# nuxbt は HOLD の本体の前後に、押さえた入力だけの行を 0.05 秒ずつ入れる
_HOLD_EDGE_SECONDS = Decimal("0.05")
# nuxbt は macro の最後の行を終えた次の周期で次の macro を始めるので、入力で終わる macro の後に離した状態を挟み、
# 続けて積んだ同じ入力が 1 回の長押しにつながらないようにする
_RELEASE_SECONDS = Decimal("0.05")
# nuxbt の controller の process が 1 秒に入力を進める周期の数 (nuxbt の CONTROLLER_LOOP_HZ)
CYCLES_PER_SECOND = 132

_BUTTON_NAMES = frozenset(_BUTTON_TOKENS.values())
_STICK_INPUT = re.compile(r"[LR]_STICK@[+-](?:0[0-9]{2}|100)[+-](?:0[0-9]{2}|100)")
# 秒数の小数は 3 桁まで。nuxbt が入力を進める周期 (約 7.6 ms) より細かい値は効かず、桁を許すと展開した macro がその分だけ長くなる
_SECONDS = re.compile(r"([0-9]+(?:\.[0-9]{1,3})?)s")
_LOOP_COUNT = re.compile(r"[0-9]{1,5}")
# LF のほかに改行として扱われうる文字。コメントの中にあると、後ろが別の行に見えたまま捨てられるので、どの行でも拒否する
_LINE_BREAK = re.compile(r"[\r\x0b\x0c\x1c-\x1e\x85\u2028\u2029]")
# コメントでない行は、タブと ASCII の表示できる文字だけを受け付ける
_UNSUPPORTED_CHARACTER = re.compile(r"[^\t\x20-\x7e]")


class InvalidMacroError(ValueError):
    pass


class Macro(NamedTuple):
    """nuxbt に渡す macro と、nuxbt が実行し終えるまでの周期の数の見込み。"""

    text: str
    cycles: int


class _Step(NamedTuple):
    inputs: tuple[str, ...]
    seconds: Decimal


class _Loop(NamedTuple):
    times: int
    body: tuple["_Node", ...]


class _Hold(NamedTuple):
    inputs: tuple[str, ...]
    body: tuple["_Node", ...]


type _Node = _Step | _Loop | _Hold


class _Line(NamedTuple):
    number: int
    depth: int
    tokens: list[str]


def compile_macro(source: str) -> Macro:
    """
    macro を検査し、nuxbt が書いたとおりに読める macro に組み直す。展開した最後の行が入力を押していれば、離す行を足す。

    :raises InvalidMacroError: 書式に合わない行がある、展開後の行数が 0、または離す行を足した後の行数が MAX_STEPS を超える
    """
    lines = _logical_lines(source)
    nodes, _ = _parse_block(lines, start=0, depth=0)
    if _count_steps(nodes) == 0:
        raise InvalidMacroError("macro expands to no steps")
    if _ends_with_input(nodes):
        nodes.append(_Step((), _RELEASE_SECONDS))
    if _count_steps(nodes) > MAX_STEPS:
        raise InvalidMacroError(f"macro expands to more than {MAX_STEPS} steps")
    return _macro(nodes)


def press_macro(buttons: Iterable[Button], *, duration: float) -> Macro:
    """``buttons`` を同時に ``duration`` 秒押して離す macro。"""
    inputs = _merge_inputs(_BUTTON_TOKENS[button] for button in buttons)
    return _input_then_release_macro(inputs, duration=duration)


def stick_macro(stick: Stick, *, x: int, y: int, duration: float) -> Macro:
    """``stick`` を (x, y) (-100〜100、右・上が正) に ``duration`` 秒倒して戻す macro。"""
    inputs = (f"{_STICK_TOKENS[stick]}@{x:+04d}{y:+04d}",)
    return _input_then_release_macro(inputs, duration=duration)


def release_macro() -> Macro:
    """入力を離したまま待つ macro。押していた入力と次の入力の間に、離した状態を挟む。"""
    return _macro([_Step((), _RELEASE_SECONDS)])


def _input_then_release_macro(inputs: tuple[str, ...], *, duration: float) -> Macro:
    return _macro([_Step(inputs, Decimal(str(duration))), _Step((), _RELEASE_SECONDS)])


def _macro(nodes: Sequence[_Node]) -> Macro:
    return Macro("\n".join(_render(nodes)), _count_cycles(nodes))


def _logical_lines(source: str) -> list[_Line]:
    lines: list[_Line] = []
    # 外側から順に、各段の字下げ。最上位の段は最初の行の字下げ (全体を字下げした macro も受け付ける) で、
    # 1 つ深い段の字下げは、外の段の字下げの後ろに空白かタブを足したもの
    indents: list[str] = []
    for number, raw in enumerate(source.replace("\r\n", "\n").split("\n"), start=1):
        line_break = _LINE_BREAK.search(raw)
        if line_break:
            raise InvalidMacroError(
                f"line {number}: unsupported line break {line_break[0]!r}; use LF or CRLF"
            )
        line = raw.rstrip(" \t")
        content = line.lstrip(" \t")
        if not content or content.startswith("#"):
            continue
        unsupported = _UNSUPPORTED_CHARACTER.search(line)
        if unsupported:
            raise InvalidMacroError(
                f"line {number}: unsupported character {unsupported[0]!r}; "
                "use ASCII text outside comments, and spaces or tabs for indentation"
            )
        indent = line[: len(line) - len(content)]
        if not indents or (indent != indents[-1] and indent.startswith(indents[-1])):
            indents.append(indent)
        elif indent in indents:
            del indents[indents.index(indent) + 1 :]
        else:
            raise InvalidMacroError(
                f"line {number}: indentation does not match any enclosing line"
            )
        lines.append(_Line(number, len(indents) - 1, content.split()))
    return lines


def _parse_block(
    lines: list[_Line], *, start: int, depth: int
) -> tuple[list[_Node], int]:
    """``start`` から字下げの深さ ``depth`` の行をまとめ、node と、次に読む行の位置を返す。"""
    nodes: list[_Node] = []
    i = start
    while i < len(lines) and lines[i].depth >= depth:
        line = lines[i]
        if line.depth > depth:
            raise InvalidMacroError(f"line {line.number}: unexpected indentation")
        head, *rest = line.tokens
        if head not in {"LOOP", "HOLD"}:
            nodes.append(_parse_step(line))
            i += 1
            continue
        if head == "LOOP" and (len(rest) != 1 or not _LOOP_COUNT.fullmatch(rest[0])):
            raise InvalidMacroError(
                f"line {line.number}: expected 'LOOP <count>' with a count of up to 5 digits"
            )
        if head == "HOLD" and not rest:
            raise InvalidMacroError(f"line {line.number}: expected 'HOLD <inputs>'")
        # 誤りは前の行のものから返すので、本体より先に HOLD の入力を検める
        held = _parse_inputs(rest, number=line.number) if head == "HOLD" else ()
        if depth >= _MAX_NESTING:
            raise InvalidMacroError(
                f"line {line.number}: blocks are nested more than {_MAX_NESTING} levels"
            )
        body, i = _parse_block(lines, start=i + 1, depth=depth + 1)
        if not body:
            raise InvalidMacroError(
                f"line {line.number}: {head} needs an indented block on the following lines"
            )
        if head == "LOOP":
            nodes.append(_Loop(int(rest[0]), tuple(body)))
        else:
            nodes.append(_Hold(held, tuple(body)))
    return nodes, i


def _parse_step(line: _Line) -> _Step:
    *names, duration = line.tokens
    seconds = _SECONDS.fullmatch(duration)
    if not seconds:
        raise InvalidMacroError(
            f"line {line.number}: expected '<inputs> <seconds>s' with up to 3 decimals "
            f"(e.g. 'A 0.1s'), got {_excerpt(duration)!r} at the end"
        )
    value = Decimal(seconds[1])
    if value > MAX_STEP_SECONDS:
        raise InvalidMacroError(
            f"line {line.number}: a step lasts at most {MAX_STEP_SECONDS}s; repeat longer steps with LOOP"
        )
    return _Step(_parse_inputs(names, number=line.number), value)


def _parse_inputs(names: list[str], *, number: int) -> tuple[str, ...]:
    for name in names:
        if name in _BUTTON_NAMES or _STICK_INPUT.fullmatch(name):
            continue
        if name.startswith(("L_STICK@", "R_STICK@")):
            raise InvalidMacroError(
                f"line {number}: stick input {_excerpt(name)!r} needs x and y as a sign and 3 digits "
                "from -100 to +100 (e.g. 'L_STICK@+100-050')"
            )
        raise InvalidMacroError(f"line {number}: unknown input {_excerpt(name)!r}")
    return _merge_inputs(names)


def _excerpt(token: str) -> str:
    return (
        token if len(token) <= _MAX_ECHOED_TOKEN else f"{token[:_MAX_ECHOED_TOKEN]}..."
    )


def _merge_inputs(*groups: Iterable[str]) -> tuple[str, ...]:
    """入力を 1 行にまとめる。nuxbt と同じく、同じスティックは後に書いた値を使い、ボタンの重複は 1 つにする。"""
    merged: dict[str, str] = {}
    for group in groups:
        for name in group:
            merged[name.split("@", 1)[0]] = name
    return tuple(merged.values())


def _count_steps(nodes: Iterable[_Node]) -> int:
    """展開後の行数。MAX_STEPS を超えた時点で数えるのをやめ、その時点の値を返す。"""
    total = 0
    for node in nodes:
        match node:
            case _Step():
                total += 1
            case _Loop(times=times, body=body):
                total += times * _count_steps(body)
            case _Hold(body=body):
                total += _count_steps(body) + 2
        if total > MAX_STEPS:
            break
    return total


def _count_cycles(nodes: Iterable[_Node]) -> int:
    """展開した行を nuxbt が実行し終えるまでの周期の数。"""
    total = 0
    for node in nodes:
        match node:
            case _Step(seconds=seconds):
                total += _step_cycles(seconds)
            case _Loop(times=times, body=body):
                total += times * _count_cycles(body)
            case _Hold(body=body):
                total += _count_cycles(body) + 2 * _step_cycles(_HOLD_EDGE_SECONDS)
    return total


def _step_cycles(seconds: Decimal) -> int:
    # nuxbt は行を始めた周期から周期ごとに経過を見て、秒数を超えたのを見た次の周期で次の行 (次の macro) を始める。
    # 0 秒の行は始めた周期で超える。経過は周期の中で読むので、秒数が周期の倍数に近いと 1 周期早く超えることがあり、
    # 多い方で数える。周期が揺れると (経過を読む時刻のずれ、大きな macro の解析)、1 行につき 1 周期まで長くかかりうるが、
    # 見込みは完了の報告のたびに正すので、多めには数えない
    if seconds == 0:
        return 1
    return math.floor(seconds * CYCLES_PER_SECOND) + 2


def _ends_with_input(nodes: Sequence[_Node]) -> bool:
    """展開した最後の行が入力を押しているか。"""
    for node in reversed(nodes):
        match node:
            case _Step(inputs=inputs):
                return bool(inputs)
            case _Hold():
                # 本体の後に、押さえた入力だけの行が入る
                return True
            case _Loop(times=times, body=body) if times and _count_steps(body):
                return _ends_with_input(body)
    return False


def _render(nodes: Iterable[_Node]) -> list[str]:
    """nuxbt に渡す macro の行。本体を 2 空白ずつ字下げする。"""
    lines: list[str] = []
    for node in nodes:
        match node:
            case _Step(inputs=inputs, seconds=seconds):
                lines.append(_render_step(inputs, seconds=seconds))
            case _Loop(times=times, body=body):
                body_lines = _render(body)
                # 回数 0 の LOOP と、展開すると空になる本体の LOOP は書かない。nuxbt は本体を展開してから回数を掛けるので、
                # 回数 0 でも、行数の上限 (_count_steps は回数 0 の本体を数えない) を超える本体まで展開する
                if times and body_lines:
                    lines.append(f"LOOP {times}")
                    lines.extend(f"  {line}" for line in body_lines)
            case _Hold(inputs=inputs, body=body):
                body_lines = _render(body)
                if body_lines:
                    lines.append(f"HOLD {' '.join(inputs)}")
                    lines.extend(f"  {line}" for line in body_lines)
                else:
                    # nuxbt は本体の無い HOLD を捨てる。前後の行は行数に数えているので、その 2 行を書く
                    edge = _render_step(inputs, seconds=_HOLD_EDGE_SECONDS)
                    lines.extend([edge, edge])
    return lines


def _render_step(inputs: Iterable[str], *, seconds: Decimal) -> str:
    return " ".join((*inputs, _format_seconds(seconds)))


def _format_seconds(seconds: Decimal) -> str:
    # nuxbt は 4 文字未満の macro を黙って捨てるので、待ちだけの 1 行 ("5s") でも 4 文字以上になるよう小数点以下を書く
    text = format(seconds, "f")
    return f"{text}s" if "." in text else f"{text}.0s"
