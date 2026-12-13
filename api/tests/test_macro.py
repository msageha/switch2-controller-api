"""
/api/macro の macro の書式 (README「入力」): 受け付けた macro が、書いたとおりの入力と秒数で実行されること。

実行される行は、nuxbt に届いた入力を、controller の process と同じく nuxbt の parser で展開して確かめる。
"""

import json

import pytest

from tests.support import ApiClient, Switches, executed_steps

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
