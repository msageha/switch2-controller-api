"""
ボタンとスティックの入力と、入力の列 (README「入力」): /api/press・/api/stick・/api/clear と、input_epoch・409・429・422。
"""

import pytest
from hypothesis import given, strategies as st

from tests.support import (
    BONDED_SWITCH,
    PAIRED_SWITCH,
    RETRY_INTERVAL,
    ApiClient,
    StartApi,
    StartConnectedApi,
    Switches,
    executed_steps,
    status,
    wait_until,
)

RELEASED = frozenset()
BONDED = {"Paired": True, "Bonded": True, "Connected": False}
INPUTS = [
    pytest.param("/api/press", {"buttons": ["a"]}, id="press"),
    pytest.param("/api/stick", {"stick": "right", "x": 0, "y": 100}, id="stick"),
    pytest.param("/api/macro", {"macro": "A 0.1s"}, id="macro"),
]


def test_press_holds_the_buttons_for_the_duration_then_releases_them(
    *, connected: ApiClient, switches: Switches
) -> None:
    response = connected.post(
        "/api/press", json={"buttons": ["a", "zr"], "duration": 0.25}
    )
    assert response.status_code == 202
    assert response.json()["macro_id"]
    steps = executed_steps(switches.sent[-1])
    assert steps[0] == (frozenset({"A", "ZR"}), 0.25)
    assert steps[-1][0] == RELEASED


def test_press_uses_0_1_seconds_by_default(
    *, connected: ApiClient, switches: Switches
) -> None:
    connected.post("/api/press", json={"buttons": ["home"]})
    assert executed_steps(switches.sent[-1])[0] == (frozenset({"HOME"}), 0.1)


def test_stick_tilts_for_the_duration_then_returns(
    *, connected: ApiClient, switches: Switches
) -> None:
    response = connected.post(
        "/api/stick", json={"stick": "left", "x": 100, "y": -50, "duration": 0.5}
    )
    assert response.status_code == 202
    steps = executed_steps(switches.sent[-1])
    assert steps[0] == (frozenset({"L_STICK@+100-050"}), 0.5)
    assert steps[-1][0] == RELEASED


def test_stick_uses_0_3_seconds_by_default(
    *, connected: ApiClient, switches: Switches
) -> None:
    connected.post("/api/stick", json={"stick": "left", "x": 0, "y": 100})
    assert executed_steps(switches.sent[-1])[0] == (
        frozenset({"L_STICK@+000+100"}),
        0.3,
    )


@pytest.mark.parametrize(("path", "body"), INPUTS)
def test_input_without_a_connection_returns_409(
    *, api: StartApi, switches: Switches, path: str, body: dict[str, object]
) -> None:
    with api() as client:
        response = client.post(path, json=body)
    assert response.status_code == 409
    assert switches.sent == []


@pytest.mark.parametrize(("path", "body"), INPUTS)
def test_input_while_waiting_for_the_switch_to_connect_returns_409(
    *, api: StartApi, switches: Switches, path: str, body: dict[str, object]
) -> None:
    with api(switch_address=PAIRED_SWITCH) as client:
        wait_until(lambda: switches.created == [None])
        response = client.post(path, json=body)
    assert response.status_code == 409
    assert switches.sent == []


@pytest.mark.parametrize(("path", "body"), INPUTS)
def test_input_after_the_controller_process_ends_returns_409(
    *, connected: ApiClient, switches: Switches, path: str, body: dict[str, object]
) -> None:
    switches.crash("RuntimeError: cannot create a Bluetooth socket")
    response = connected.post(path, json=body)
    assert response.status_code == 409
    assert switches.sent == []


def test_input_beyond_60_seconds_of_backlog_returns_429_until_the_input_finishes(
    *, connected: ApiClient, switches: Switches
) -> None:
    long_macro = connected.post("/api/macro", json={"macro": "LOOP 100\n  A 1s"})
    assert long_macro.status_code == 202
    pending = status(connected)["pending_input_seconds"]
    assert pending > 100
    rejected = connected.post("/api/press", json={"buttons": ["b"]})
    assert rejected.status_code == 429
    # 見込みが 60 秒分まで減るまでの秒数 (整数に切り上げる)
    assert pending - 60 <= int(rejected.headers["Retry-After"]) < pending - 59
    switches.finish(long_macro.json()["macro_id"])
    assert connected.post("/api/press", json={"buttons": ["b"]}).status_code == 202


def test_waiting_input_is_counted_down_as_it_runs(
    *, connected: ApiClient, switches: Switches
) -> None:
    connected.post("/api/press", json={"buttons": ["a"], "duration": 30})
    before = status(connected)["pending_input_seconds"]
    switches.clock.advance(20)
    after = status(connected)["pending_input_seconds"]
    # nuxbt は入力を約 7.6 ms の周期で進めるので、経過は周期の単位で数える
    assert before - after == pytest.approx(20, abs=0.01)


def test_waiting_input_starts_counting_down_when_the_previous_input_finishes(
    *, connected: ApiClient, switches: Switches
) -> None:
    first = connected.post("/api/press", json={"buttons": ["a"], "duration": 10})
    first_seconds = status(connected)["pending_input_seconds"]
    connected.post("/api/press", json={"buttons": ["b"], "duration": 10})
    second_seconds = status(connected)["pending_input_seconds"] - first_seconds
    # 1 つ目は遅れ、送ってから 15 秒後に終わった
    switches.clock.advance(15)
    switches.finish(first.json()["macro_id"])
    assert status(connected)["pending_input_seconds"] == pytest.approx(second_seconds)


def test_waiting_input_is_discarded_when_the_connection_is_lost(
    *, connected: ApiClient, switches: Switches
) -> None:
    connected.post("/api/macro", json={"macro": "LOOP 200\n  A 1s"})
    assert connected.post("/api/press", json={"buttons": ["b"]}).status_code == 429
    switches.crash("RuntimeError: the Switch disconnected")
    switches.clock.advance(RETRY_INTERVAL)
    wait_until(lambda: len(switches.created) == 2)
    switches.connect(PAIRED_SWITCH)
    assert status(connected)["pending_input_seconds"] == 0
    assert connected.post("/api/press", json={"buttons": ["b"]}).status_code == 202


def test_clear_discards_waiting_input_so_that_new_input_is_accepted(
    *, connected: ApiClient, switches: Switches
) -> None:
    connected.post("/api/press", json={"buttons": ["a"], "duration": 60})
    assert connected.post("/api/clear").status_code == 202
    # 残るのは、押している入力を離して待つ行だけ
    assert executed_steps(*switches.sent) == [(RELEASED, 0.05)]
    assert status(connected)["pending_input_seconds"] < 1
    assert connected.post("/api/press", json={"buttons": ["b"]}).status_code == 202


def test_clear_without_a_connection_does_nothing(
    *, api: StartApi, switches: Switches
) -> None:
    with api() as client:
        response = client.post("/api/clear")
    assert response.status_code == 202
    assert switches.sent == []


@pytest.mark.parametrize(("path", "body"), INPUTS)
def test_input_with_the_current_input_epoch_is_accepted(
    *, connected: ApiClient, switches: Switches, path: str, body: dict[str, object]
) -> None:
    epoch = status(connected)["input_epoch"]
    response = connected.post(path, json={**body, "input_epoch": epoch})
    assert response.status_code == 202
    assert len(switches.sent) == 1


@pytest.mark.parametrize(("path", "body"), INPUTS)
def test_input_made_before_clear_returns_409_and_is_not_sent(
    *, connected: ApiClient, switches: Switches, path: str, body: dict[str, object]
) -> None:
    before = status(connected)["input_epoch"]
    cleared = connected.post("/api/clear")
    after = cleared.json()["input_epoch"]
    assert after not in {None, before}
    assert status(connected)["input_epoch"] == after
    sent_before = len(switches.sent)
    response = connected.post(path, json={**body, "input_epoch": before})
    assert response.status_code == 409
    assert len(switches.sent) == sent_before
    assert connected.post(path, json={**body, "input_epoch": after}).status_code == 202


def test_input_made_before_the_switch_reconnects_returns_409(
    *, connected: ApiClient, switches: Switches
) -> None:
    before = status(connected)["input_epoch"]
    switches.lose_connection()
    switches.connect(PAIRED_SWITCH)
    after = status(connected)["input_epoch"]
    response = connected.post(
        "/api/press", json={"buttons": ["a"], "input_epoch": before}
    )
    assert after not in {None, before}
    assert response.status_code == 409
    assert switches.sent == []


def test_input_made_before_api_reconnect_returns_409(
    *, api: StartApi, switches: Switches
) -> None:
    switches.devices[BONDED_SWITCH] = BONDED
    with api() as client:
        client.post("/api/pair")
        switches.connect(BONDED_SWITCH)
        wait_until(lambda: status(client)["state"] == "connected")
        before = status(client)["input_epoch"]
        client.post("/api/reconnect")
        switches.connect(BONDED_SWITCH)
        wait_until(lambda: status(client)["state"] == "connected")
        response = client.post(
            "/api/press", json={"buttons": ["a"], "input_epoch": before}
        )
        after = status(client)["input_epoch"]
    assert response.status_code == 409
    assert after not in {None, before}
    assert switches.sent == []


def test_input_made_before_the_api_restarts_returns_409(
    *, api: StartApi, switches: Switches
) -> None:
    with api() as client:
        client.post("/api/pair")
        switches.connect(PAIRED_SWITCH)
        wait_until(lambda: status(client)["state"] == "connected")
        before = status(client)["input_epoch"]
    with api() as client:
        # 本体からの再接続を待ち受け直し、本体が接続してくる
        wait_until(lambda: status(client)["state"] == "connecting")
        switches.connect(PAIRED_SWITCH)
        wait_until(lambda: status(client)["state"] == "connected")
        response = client.post(
            "/api/press", json={"buttons": ["a"], "input_epoch": before}
        )
    assert response.status_code == 409
    assert switches.sent == []


def test_clear_sent_again_with_the_same_input_epoch_returns_409_and_keeps_later_input(
    *, connected: ApiClient
) -> None:
    before = status(connected)["input_epoch"]
    cleared = connected.post("/api/clear", json={"input_epoch": before})
    assert cleared.status_code == 202
    after = cleared.json()["input_epoch"]
    assert after not in {None, before}
    later = connected.post(
        "/api/macro", json={"macro": "LOOP 30\n  A 1s", "input_epoch": after}
    )
    assert later.status_code == 202
    waiting = status(connected)["pending_input_seconds"]
    assert waiting > 1
    again = connected.post("/api/clear", json={"input_epoch": before})
    assert again.status_code == 409
    assert status(connected)["pending_input_seconds"] == pytest.approx(waiting, abs=1)
    assert status(connected)["input_epoch"] == after


def test_input_epoch_is_null_without_a_connection(*, api: StartApi) -> None:
    with api() as client:
        assert status(client)["input_epoch"] is None
        assert client.post("/api/clear").json() == {"input_epoch": None}
        stale = client.post("/api/clear", json={"input_epoch": "read-before"})
    assert stale.status_code == 409


@pytest.mark.parametrize(
    "body",
    [
        pytest.param({"buttons": []}, id="no button"),
        pytest.param({"buttons": ["start"]}, id="unknown button"),
        pytest.param({"buttons": ["a"], "duration": 0}, id="0 seconds"),
        pytest.param({"buttons": ["a"], "duration": 60.001}, id="over 60 seconds"),
        pytest.param({"buttons": ["a"], "input_epoch": None}, id="null input_epoch"),
    ],
)
def test_invalid_press_returns_422(
    *, connected: ApiClient, switches: Switches, body: dict[str, object]
) -> None:
    sent_before = len(switches.sent)
    response = connected.post("/api/press", json=body)
    assert response.status_code == 422
    assert len(switches.sent) == sent_before


@pytest.mark.parametrize(
    "body",
    [
        pytest.param({"stick": "left", "x": 101, "y": 0}, id="x over 100"),
        pytest.param({"stick": "left", "x": 0, "y": -101}, id="y under -100"),
        pytest.param({"stick": "middle", "x": 0, "y": 0}, id="unknown stick"),
    ],
)
def test_invalid_stick_returns_422(
    *, connected: ApiClient, body: dict[str, object]
) -> None:
    assert connected.post("/api/stick", json=body).status_code == 422


def test_invalid_input_is_not_echoed_in_the_error(connected: ApiClient) -> None:
    response = connected.post(
        "/api/press",
        content='{"buttons": ["a"], "duration": NaN}',
        headers={"Content-Type": "application/json"},
    )
    assert response.status_code == 422
    assert all("input" not in error for error in response.json()["detail"])


# README「入力」の、API のボタン名と、macro に書く同じ入力の名前 (README は同じ順に並べる)
BUTTON_INPUTS = {
    "a": "A",
    "b": "B",
    "x": "X",
    "y": "Y",
    "l": "L",
    "r": "R",
    "zl": "ZL",
    "zr": "ZR",
    "plus": "PLUS",
    "minus": "MINUS",
    "home": "HOME",
    "capture": "CAPTURE",
    "l3": "L_STICK_PRESS",
    "r3": "R_STICK_PRESS",
    "up": "DPAD_UP",
    "down": "DPAD_DOWN",
    "left": "DPAD_LEFT",
    "right": "DPAD_RIGHT",
}
STICK_INPUTS = {"left": "L_STICK", "right": "R_STICK"}
# 押す・倒す秒数として受け付ける値 (0 より大きく 60 以下) と、受け付けない値
DURATIONS = st.floats(min_value=0, max_value=60, exclude_min=True)
INVALID_DURATIONS = st.floats(max_value=0, allow_infinity=False) | st.floats(
    min_value=60, exclude_min=True, allow_infinity=False
)
# スティックの値として受け付けない整数 (-100〜100 の外)
BEYOND_100 = st.integers(min_value=101) | st.integers(max_value=-101)


@given(
    buttons=st.lists(st.sampled_from(list(BUTTON_INPUTS)), min_size=1, unique=True),
    duration=DURATIONS,
)
def test_press_holds_any_buttons_for_any_duration_up_to_60_seconds(
    *, start_connected_api: StartConnectedApi, buttons: list[str], duration: float
) -> None:
    with start_connected_api() as (client, switches):
        response = client.post(
            "/api/press", json={"buttons": buttons, "duration": duration}
        )
        assert response.status_code == 202
        steps = executed_steps(*switches.sent)
    assert steps[0] == (frozenset(BUTTON_INPUTS[b] for b in buttons), duration)
    # 押した後は離し、ほかの入力を入れない。離している行の数と秒数は README が定めない
    assert {inputs for inputs, _ in steps[1:]} == {RELEASED}


@given(
    buttons=st.lists(st.sampled_from(list(BUTTON_INPUTS)), min_size=1, unique=True),
    duration=INVALID_DURATIONS,
)
def test_press_for_a_duration_out_of_range_returns_422(
    *, start_connected_api: StartConnectedApi, buttons: list[str], duration: float
) -> None:
    with start_connected_api() as (client, switches):
        response = client.post(
            "/api/press", json={"buttons": buttons, "duration": duration}
        )
        assert response.status_code == 422
        assert switches.sent == []


@given(
    buttons=st.lists(st.text(max_size=10), min_size=1).filter(
        lambda buttons: not set(buttons) <= BUTTON_INPUTS.keys()
    )
)
def test_press_with_an_unknown_button_returns_422(
    *, start_connected_api: StartConnectedApi, buttons: list[str]
) -> None:
    with start_connected_api() as (client, switches):
        assert client.post("/api/press", json={"buttons": buttons}).status_code == 422
        assert switches.sent == []


@given(
    stick=st.sampled_from(list(STICK_INPUTS)),
    x=st.integers(-100, 100),
    y=st.integers(-100, 100),
    duration=DURATIONS,
)
def test_stick_tilts_to_any_position_for_any_duration_up_to_60_seconds(
    *,
    start_connected_api: StartConnectedApi,
    stick: str,
    x: int,
    y: int,
    duration: float,
) -> None:
    with start_connected_api() as (client, switches):
        response = client.post(
            "/api/stick", json={"stick": stick, "x": x, "y": y, "duration": duration}
        )
        assert response.status_code == 202
        steps = executed_steps(*switches.sent)
    assert steps[0] == (
        frozenset({f"{STICK_INPUTS[stick]}@{x:+04d}{y:+04d}"}),
        duration,
    )
    assert {inputs for inputs, _ in steps[1:]} == {RELEASED}


@given(
    stick=st.sampled_from(list(STICK_INPUTS)),
    position=st.tuples(BEYOND_100, st.integers())
    | st.tuples(st.integers(), BEYOND_100),
)
def test_stick_beyond_100_returns_422(
    *, start_connected_api: StartConnectedApi, stick: str, position: tuple[int, int]
) -> None:
    x, y = position
    with start_connected_api() as (client, switches):
        response = client.post("/api/stick", json={"stick": stick, "x": x, "y": y})
        assert response.status_code == 422
        assert switches.sent == []


@given(
    stick=st.sampled_from(list(STICK_INPUTS)),
    x=st.integers(-100, 100),
    y=st.integers(-100, 100),
    duration=INVALID_DURATIONS,
)
def test_stick_for_a_duration_out_of_range_returns_422(
    *,
    start_connected_api: StartConnectedApi,
    stick: str,
    x: int,
    y: int,
    duration: float,
) -> None:
    with start_connected_api() as (client, switches):
        response = client.post(
            "/api/stick", json={"stick": stick, "x": x, "y": y, "duration": duration}
        )
        assert response.status_code == 422
        assert switches.sent == []
