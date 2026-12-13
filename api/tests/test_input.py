"""ボタンとスティックの入力と、入力の列 (README「入力」): /api/press・/api/stick・/api/clear と、409・429・422。"""

import pytest

from tests.support import (
    PAIRED_SWITCH,
    RETRY_INTERVAL,
    ApiClient,
    StartApi,
    Switches,
    executed_steps,
    status,
    wait_until,
)

RELEASED = frozenset()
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


@pytest.mark.parametrize(
    "body",
    [
        pytest.param({"buttons": []}, id="no button"),
        pytest.param({"buttons": ["start"]}, id="unknown button"),
        pytest.param({"buttons": ["a"], "duration": 0}, id="0 seconds"),
        pytest.param({"buttons": ["a"], "duration": 60.001}, id="over 60 seconds"),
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
