"""Switch との接続 (README「接続」): ペアリング・再接続・切断・接続状態と、API が起動し直したときの再接続の対象。"""

import socket
import time
from dataclasses import dataclass
from pathlib import Path

import pytest

from tests.support import (
    ADAPTER_ADDRESS,
    BONDED_SWITCH,
    OTHER_SWITCH,
    PAIRED_SWITCH,
    RETRY_INTERVAL,
    ApiClient,
    StartApi,
    Switches,
    status,
    wait_for_one_check,
    wait_until,
)

BONDED = {"Paired": True, "Bonded": True, "Connected": False}
# handshake が期限までに終わらなかったときに、controller の process が残す理由
HANDSHAKE_TIMED_OUT = (
    "the Switch connected, but the connection did not finish within 60s"
)


def test_api_without_a_target_does_not_connect_until_paired(
    *, api: StartApi, switches: Switches, notify_socket: socket.socket
) -> None:
    with api() as client:
        wait_for_one_check(notify_socket)
        body = status(client)
    assert body["state"] == "disconnected"
    assert body["mode"] == "reconnect"
    assert body["switch_address"] is None
    assert switches.created == []


def test_pairing_makes_the_connected_switch_the_target(
    *, api: StartApi, switches: Switches
) -> None:
    with api() as client:
        response = client.post("/api/pair")
        assert response.status_code == 202
        assert response.json()["mode"] == "pairing"
        switches.connect(OTHER_SWITCH)
        wait_until(lambda: status(client)["switch_address"] == OTHER_SWITCH)
        body = status(client)
    assert body["state"] == "connected"
    assert body["mode"] == "reconnect"
    assert body["player"] == 1
    assert switches.created == [None]


def test_pairing_the_current_target_again_returns_to_reconnect(
    *, api: StartApi, switches: Switches
) -> None:
    with api(switch_address=PAIRED_SWITCH) as client:
        wait_until(lambda: switches.created == [None])
        client.post("/api/pair")
        switches.connect(PAIRED_SWITCH)
        wait_until(lambda: status(client)["mode"] == "reconnect")
        body = status(client)
    assert body["state"] == "connected"
    assert body["switch_address"] == PAIRED_SWITCH


def test_pairing_reports_why_the_controller_failed_while_being_created(
    *, api: StartApi, switches: Switches
) -> None:
    error = "RuntimeError: cannot create a Bluetooth socket <- OSError: [Errno 97] Address family not supported by protocol"
    with api() as client:
        switches.next_controller_fails(error)
        response = client.post("/api/pair")
    assert response.status_code == 202
    assert response.json()["state"] == "crashed"
    assert response.json()["error"] == error


def test_pairing_ends_when_the_controller_process_exits_while_starting(
    *, api: StartApi, switches: Switches
) -> None:
    with api() as client:
        switches.next_controller_exits_while_initializing()
        started = time.monotonic()
        response = client.post("/api/pair")
        elapsed = time.monotonic() - started
    assert response.status_code == 202
    assert response.json()["state"] == "crashed"
    # 待ち続けると、偽物が 5 秒後に controller を crashed にするまで戻らない
    assert elapsed < 3


def test_pairing_fails_and_the_api_exits_when_the_command_manager_exits(
    *, api: StartApi, switches: Switches, exits: list[int]
) -> None:
    with api() as client:
        switches.command_manager_exits_before_creating()
        with pytest.raises(Exception, match="command manager"):
            client.post("/api/pair")
        wait_until(lambda: exits == [1])
    exits.clear()


def test_requests_while_bluetoothd_does_not_answer_end_within_seconds(
    *, api: StartApi, switches: Switches
) -> None:
    with api() as client:
        switches.bluetoothd_hangs = True
        started = time.monotonic()
        pair = client.post("/api/pair")
        body = status(client)
        elapsed = time.monotonic() - started
    assert pair.status_code == 503
    assert body["bluetooth"] is None
    # 期限を置かないと、問い合わせのたびに D-Bus の既定の timeout (25 秒) まで待つ
    assert elapsed < 10


def test_pairing_keeps_the_previous_target_until_a_switch_connects(
    *, api: StartApi, switches: Switches
) -> None:
    with api(switch_address=PAIRED_SWITCH) as client:
        wait_until(lambda: switches.created == [None])
        client.post("/api/pair")
        body = status(client)
    assert body["mode"] == "pairing"
    assert body["switch_address"] == PAIRED_SWITCH


def test_pairing_listener_that_stops_is_created_again(
    *, api: StartApi, switches: Switches
) -> None:
    with api() as client:
        client.post("/api/pair")
        switches.crash(HANDSHAKE_TIMED_OUT)
        wait_until(lambda: status(client)["error"] == HANDSHAKE_TIMED_OUT)
        assert status(client)["state"] == "crashed"
        switches.clock.advance(RETRY_INTERVAL)
        wait_until(lambda: len(switches.created) == 2)
        body = status(client)
    assert switches.created == [None, None]
    assert body["state"] == "connecting"
    assert body["mode"] == "pairing"


def test_pairing_listener_is_kept_while_waiting(
    *, api: StartApi, switches: Switches, notify_socket: socket.socket
) -> None:
    with api() as client:
        client.post("/api/pair")
        switches.clock.advance(RETRY_INTERVAL)
        wait_for_one_check(notify_socket)
    assert switches.created == [None]


@pytest.mark.parametrize(
    "unavailable",
    ["adapter_available", "bluetoothd_available"],
    ids=["no adapter", "bluetoothd is not running"],
)
def test_pairing_without_bluetooth_returns_503_and_is_tried_again(
    *, api: StartApi, switches: Switches, unavailable: str
) -> None:
    setattr(switches, unavailable, False)
    with api() as client:
        response = client.post("/api/pair")
        assert response.status_code == 503
        setattr(switches, unavailable, True)
        switches.clock.advance(RETRY_INTERVAL)
        wait_until(lambda: switches.created == [None])
        assert status(client)["mode"] == "pairing"


def test_reconnect_without_a_target_returns_409(api: StartApi) -> None:
    with api() as client:
        response = client.post("/api/reconnect")
    assert response.status_code == 409


def test_reconnect_with_an_invalid_address_returns_422(api: StartApi) -> None:
    with api() as client:
        response = client.post(
            "/api/reconnect", json={"switch_address": "AA:BB:CC:DD:EE"}
        )
    assert response.status_code == 422


def test_reconnect_to_a_switch_without_link_key_waits_for_it_to_connect(
    *, api: StartApi, switches: Switches
) -> None:
    with api() as client:
        response = client.post("/api/reconnect", json={"switch_address": PAIRED_SWITCH})
    assert response.status_code == 202
    assert response.json()["mode"] == "reconnect"
    assert response.json()["switch_address"] == PAIRED_SWITCH
    assert switches.created == [None]


def test_reconnect_to_a_bonded_switch_connects_to_it(
    *, api: StartApi, switches: Switches
) -> None:
    switches.devices[BONDED_SWITCH] = BONDED
    with api() as client:
        response = client.post("/api/reconnect", json={"switch_address": BONDED_SWITCH})
    assert response.status_code == 202
    assert switches.created == [BONDED_SWITCH]


def test_reconnect_returns_when_the_switch_connects_before_reconnecting_is_seen(
    *, api: StartApi, switches: Switches
) -> None:
    switches.devices[BONDED_SWITCH] = BONDED
    with api() as client:
        switches.next_controller_connects_while_initializing(BONDED_SWITCH)
        response = client.post("/api/reconnect", json={"switch_address": BONDED_SWITCH})
    assert response.status_code == 202
    assert response.json()["state"] == "connected"


def test_reconnect_while_connected_to_a_switch_without_link_key_returns_409(
    *, connected: ApiClient, switches: Switches
) -> None:
    response = connected.post("/api/reconnect")
    assert response.status_code == 409
    assert status(connected)["state"] == "connected"
    assert switches.created == [None]


def test_reconnect_while_connected_to_a_bonded_switch_connects_again(
    *, api: StartApi, switches: Switches
) -> None:
    switches.devices[BONDED_SWITCH] = BONDED
    with api() as client:
        client.post("/api/pair")
        switches.connect(BONDED_SWITCH)
        wait_until(lambda: status(client)["switch_address"] == BONDED_SWITCH)
        response = client.post("/api/reconnect")
    assert response.status_code == 202
    assert switches.created == [None, BONDED_SWITCH]


def test_reconnect_when_bluetoothd_does_not_answer_returns_503_and_keeps_the_target(
    *, api: StartApi, switches: Switches
) -> None:
    with api(switch_address=PAIRED_SWITCH) as client:
        wait_until(lambda: switches.created == [None])
        switches.bluetoothd_available = False
        response = client.post("/api/reconnect", json={"switch_address": OTHER_SWITCH})
        body = status(client)
    assert response.status_code == 503
    assert body["switch_address"] == PAIRED_SWITCH


def test_reconnect_that_cannot_create_the_controller_returns_503_and_keeps_trying_the_new_target(
    *, api: StartApi, switches: Switches
) -> None:
    with api() as client:
        client.post("/api/disconnect")
        switches.adapter_available = False
        response = client.post("/api/reconnect", json={"switch_address": OTHER_SWITCH})
        assert response.status_code == 503
        body = status(client)
        assert body["switch_address"] == OTHER_SWITCH
        assert body["mode"] == "reconnect"
        switches.adapter_available = True
        switches.clock.advance(RETRY_INTERVAL)
        wait_until(lambda: switches.created == [None])


def test_listener_for_a_switch_without_link_key_is_kept_while_waiting(
    *, api: StartApi, switches: Switches, notify_socket: socket.socket
) -> None:
    with api(switch_address=PAIRED_SWITCH):
        wait_until(lambda: switches.created == [None])
        switches.clock.advance(RETRY_INTERVAL)
        wait_for_one_check(notify_socket)
    assert switches.created == [None]


def test_listener_for_a_switch_without_link_key_that_stops_is_created_again(
    *, api: StartApi, switches: Switches
) -> None:
    with api(switch_address=PAIRED_SWITCH) as client:
        wait_until(lambda: switches.created == [None])
        switches.crash(HANDSHAKE_TIMED_OUT)
        switches.clock.advance(RETRY_INTERVAL)
        wait_until(lambda: switches.created == [None, None])
        body = status(client)
    assert body["state"] == "connecting"
    assert body["mode"] == "reconnect"


def test_controller_process_killed_by_a_signal_is_crashed_and_created_again(
    *, connected: ApiClient, switches: Switches
) -> None:
    switches.kill_controller_process()
    body = status(connected)
    assert body["state"] == "crashed"
    assert body["error"] is not None
    switches.clock.advance(RETRY_INTERVAL)
    wait_until(lambda: switches.created == [None, None])


@dataclass
class _Reconnecting:
    """link key のある Switch へ API がこちらから再接続を試すところを、テストから進める。"""

    client: ApiClient
    switches: Switches
    notify_socket: socket.socket
    # 確かめた試行の回数。次の試行の時刻の前に作られた controller の数をこれと比べ、待ち受けに移った直後のような予定外の試行も
    # 失敗にする
    attempts: int = 0

    def wait_for_attempt(self, number: int) -> None:
        """``number`` 回目の試行を API が始め、controller を作り終えるまで待つ (作っている間、/api/status は待たされる)。"""
        wait_until(lambda: len(self.switches.created) >= number)
        status(self.client)
        assert self.switches.created == [BONDED_SWITCH] * number
        self.attempts = number

    def listen(self) -> None:
        """今の controller が Switch からの接続の待ち受けに移り (こちらからの試行が失敗した等)、API がそれを見るまで待つ。"""
        self.switches.listen()
        wait_for_one_check(self.notify_socket)

    def assert_next_attempt_after(self, seconds: float) -> None:
        """時計を進めると、``seconds`` 秒が過ぎたときに初めて次の試行を始めることを確かめる。"""
        self.switches.clock.advance(seconds - 1)
        wait_for_one_check(self.notify_socket)
        assert len(self.switches.created) == self.attempts
        self.switches.clock.advance(1)
        self.wait_for_attempt(self.attempts + 1)


def test_bonded_switch_that_does_not_answer_is_reconnected_to_at_intervals_doubling_up_to_retry_interval(
    *, api: StartApi, switches: Switches, notify_socket: socket.socket
) -> None:
    switches.devices[BONDED_SWITCH] = BONDED
    with api(switch_address=BONDED_SWITCH, retry_interval=45) as client:
        reconnecting = _Reconnecting(client, switches, notify_socket)
        reconnecting.wait_for_attempt(1)
        for seconds in (10, 20, 40, 45, 45):
            reconnecting.listen()
            reconnecting.assert_next_attempt_after(seconds)


def test_reconnect_interval_starts_again_from_10_seconds_once_the_switch_connects(
    *, api: StartApi, switches: Switches, notify_socket: socket.socket
) -> None:
    switches.devices[BONDED_SWITCH] = BONDED
    with api(switch_address=BONDED_SWITCH) as client:
        reconnecting = _Reconnecting(client, switches, notify_socket)
        reconnecting.wait_for_attempt(1)
        reconnecting.listen()
        reconnecting.assert_next_attempt_after(10)
        switches.connect(BONDED_SWITCH)
        wait_for_one_check(notify_socket)
        # 接続が切れ、nuxbt の再接続も失敗した後の最初の試行。その時刻は README が定めていないので確かめない
        reconnecting.listen()
        switches.clock.advance(RETRY_INTERVAL)
        reconnecting.wait_for_attempt(3)
        for seconds in (10, 20):
            reconnecting.listen()
            reconnecting.assert_next_attempt_after(seconds)


def test_reconnect_interval_starts_again_from_10_seconds_after_api_reconnect(
    *, api: StartApi, switches: Switches, notify_socket: socket.socket
) -> None:
    switches.devices[BONDED_SWITCH] = BONDED
    with api(switch_address=BONDED_SWITCH) as client:
        reconnecting = _Reconnecting(client, switches, notify_socket)
        reconnecting.wait_for_attempt(1)
        reconnecting.listen()
        reconnecting.assert_next_attempt_after(10)
        assert client.post("/api/reconnect").status_code == 202
        reconnecting.wait_for_attempt(3)
        for seconds in (10, 20):
            reconnecting.listen()
            reconnecting.assert_next_attempt_after(seconds)


def test_listener_opened_after_a_long_reconnect_fails_is_kept_for_10_seconds(
    *, api: StartApi, switches: Switches, notify_socket: socket.socket
) -> None:
    switches.devices[BONDED_SWITCH] = BONDED
    with api(switch_address=BONDED_SWITCH) as client:
        reconnecting = _Reconnecting(client, switches, notify_socket)
        reconnecting.wait_for_attempt(1)
        # 次の試行の時刻 (作ってから 10 秒後) を過ぎてから、試行が失敗して待ち受けに移る
        switches.clock.advance(30)
        wait_for_one_check(notify_socket)
        assert len(switches.created) == 1
        reconnecting.listen()
        reconnecting.assert_next_attempt_after(10)


def test_reconnecting_to_a_bonded_switch_that_does_not_finish_is_started_again(
    *, api: StartApi, switches: Switches
) -> None:
    switches.devices[BONDED_SWITCH] = BONDED
    with api(switch_address=BONDED_SWITCH):
        wait_until(lambda: switches.created == [BONDED_SWITCH])

        # Controller が再接続を見始める時刻 (1 秒の周期のどこか) に合わせられないので、作り直すまで時間を進め続ける
        def created_again_after_advancing() -> bool:
            switches.clock.advance(RETRY_INTERVAL)
            return switches.created == [BONDED_SWITCH, BONDED_SWITCH]

        wait_until(created_again_after_advancing)


def test_disconnect_stops_connecting_but_keeps_the_target(
    *, connected: ApiClient, switches: Switches, notify_socket: socket.socket
) -> None:
    response = connected.post("/api/disconnect")
    assert response.status_code == 200
    assert response.json()["state"] == "disconnected"
    assert response.json()["mode"] == "stopped"
    assert response.json()["switch_address"] == PAIRED_SWITCH
    switches.clock.advance(RETRY_INTERVAL)
    wait_for_one_check(notify_socket)
    assert status(connected)["state"] == "disconnected"
    assert switches.created == [None]


def test_reconnect_after_disconnect_uses_the_kept_target(
    *, connected: ApiClient, switches: Switches
) -> None:
    connected.post("/api/disconnect")
    response = connected.post("/api/reconnect")
    assert response.status_code == 202
    assert response.json()["mode"] == "reconnect"
    assert response.json()["switch_address"] == PAIRED_SWITCH
    assert switches.created == [None, None]


def test_a_different_switch_connecting_while_waiting_gets_no_input_and_is_disconnected(
    *, api: StartApi, switches: Switches
) -> None:
    with api(switch_address=PAIRED_SWITCH) as client:
        wait_until(lambda: switches.created == [None])
        switches.connect(OTHER_SWITCH)
        body = status(client)
        assert body["state"] == "connecting"
        assert body["switch_address"] == PAIRED_SWITCH
        assert client.post("/api/press", json={"buttons": ["a"]}).status_code == 409
        # 待ち受けを作り直して、その Switch との接続を切る
        wait_until(lambda: switches.created == [None, None])
    assert switches.sent == []


def test_target_is_remembered_after_the_api_restarts(
    *, api: StartApi, switches: Switches
) -> None:
    with api() as client:
        client.post("/api/pair")
        switches.connect(OTHER_SWITCH)
        wait_until(lambda: status(client)["switch_address"] == OTHER_SWITCH)
    with api() as client:
        body = status(client)
        # 本体からの再接続を待ち受け直す
        wait_until(lambda: switches.created == [None, None])
    assert body["switch_address"] == OTHER_SWITCH
    assert body["mode"] == "reconnect"


def test_pairing_stops_with_the_previous_target_when_the_api_restarts(
    *, api: StartApi, switches: Switches, notify_socket: socket.socket
) -> None:
    with api(switch_address=PAIRED_SWITCH) as client:
        wait_until(lambda: switches.created == [None])
        client.post("/api/pair")
    # 前の対象は SWITCH_ADDRESS ではなく、残した file から読む
    with api(switch_address=None) as client:
        switches.clock.advance(RETRY_INTERVAL)
        wait_for_one_check(notify_socket)
        body = status(client)
    assert body["mode"] == "stopped"
    assert body["switch_address"] == PAIRED_SWITCH
    assert switches.created == [None, None]


def test_target_is_forgotten_when_the_saved_file_is_removed(
    *, api: StartApi, switches: Switches, state_directory: Path
) -> None:
    with api() as client:
        client.post("/api/pair")
        switches.connect(OTHER_SWITCH)
        wait_until(lambda: status(client)["switch_address"] == OTHER_SWITCH)
        client.post("/api/disconnect")
    (state_directory / "reconnect-target.json").unlink()
    with api() as client:
        body = status(client)
    assert body["switch_address"] is None
    assert body["mode"] == "reconnect"


def test_switch_that_connects_right_before_the_api_stops_is_remembered(
    *, api: StartApi, switches: Switches
) -> None:
    with api() as client:
        client.post("/api/pair")
        switches.connect(OTHER_SWITCH)
    with api() as client:
        body = status(client)
    assert body["switch_address"] == OTHER_SWITCH
    assert body["mode"] == "reconnect"


def test_disconnect_is_remembered_after_the_api_restarts(
    *, api: StartApi, switches: Switches, notify_socket: socket.socket
) -> None:
    with api() as client:
        client.post("/api/pair")
        switches.connect(OTHER_SWITCH)
        wait_until(lambda: status(client)["switch_address"] == OTHER_SWITCH)
        client.post("/api/disconnect")
    with api() as client:
        switches.clock.advance(RETRY_INTERVAL)
        wait_for_one_check(notify_socket)
        body = status(client)
    assert body["mode"] == "stopped"
    assert body["switch_address"] == OTHER_SWITCH
    assert switches.created == [None]


def test_disconnect_that_could_not_be_saved_is_saved_once_the_directory_is_back(
    *, api: StartApi, switches: Switches, state_directory: Path, tmp_path: Path
) -> None:
    with api() as client:
        client.post("/api/pair")
        switches.connect(OTHER_SWITCH)
        wait_until(lambda: status(client)["switch_address"] == OTHER_SWITCH)
        [saved] = state_directory.iterdir()
        before = saved.read_bytes()
        moved = state_directory.rename(tmp_path / "moved")
        client.post("/api/disconnect")
        moved.rename(state_directory)
        wait_until(lambda: saved.read_bytes() != before)
    with api() as client:
        body = status(client)
    assert body["mode"] == "stopped"


def test_disconnect_right_after_a_switch_connects_keeps_that_switch_as_the_target(
    *, api: StartApi, switches: Switches
) -> None:
    with api() as client:
        client.post("/api/pair")
        switches.connect(OTHER_SWITCH)
        response = client.post("/api/disconnect")
    assert response.json()["switch_address"] == OTHER_SWITCH


def test_target_from_the_setting_is_remembered_after_the_setting_is_removed(
    *, api: StartApi, switches: Switches
) -> None:
    with api(switch_address=PAIRED_SWITCH):
        pass
    with api(switch_address=None) as client:
        body = status(client)
    assert body["switch_address"] == PAIRED_SWITCH


def test_remembered_target_takes_precedence_over_the_switch_address_setting(
    *, api: StartApi, switches: Switches
) -> None:
    with api() as client:
        client.post("/api/pair")
        switches.connect(OTHER_SWITCH)
        wait_until(lambda: status(client)["switch_address"] == OTHER_SWITCH)
    with api(switch_address=PAIRED_SWITCH) as client:
        body = status(client)
    assert body["switch_address"] == OTHER_SWITCH


def test_api_does_not_start_when_the_remembered_target_is_unreadable(
    *, api: StartApi, switches: Switches, state_directory: Path
) -> None:
    with api() as client:
        client.post("/api/pair")
        switches.connect(OTHER_SWITCH)
        wait_until(lambda: status(client)["switch_address"] == OTHER_SWITCH)
    [saved] = state_directory.iterdir()
    saved.write_text("{", encoding="utf-8")
    with pytest.raises(Exception, match=saved.name), api():
        pass


def test_status_reports_what_bluez_knows_about_the_target(
    *, api: StartApi, switches: Switches
) -> None:
    switches.devices[BONDED_SWITCH] = {
        "Paired": True,
        "Bonded": True,
        "Connected": False,
    }
    with api(switch_address=BONDED_SWITCH) as client:
        wait_until(lambda: switches.created == [BONDED_SWITCH])
        # API は controller を作る前に残った接続を切るので、接続は作った後に起こす
        switches.devices[BONDED_SWITCH]["Connected"] = True
        body = status(client)
    assert body["bluetooth"] == {
        "adapter_address": ADAPTER_ADDRESS,
        "switch_paired": True,
        "switch_bonded": True,
        "switch_connected": True,
    }


def test_error_stays_until_a_switch_connects(
    *, api: StartApi, switches: Switches
) -> None:
    with api() as client:
        client.post("/api/pair")
        switches.crash(HANDSHAKE_TIMED_OUT)
        switches.clock.advance(RETRY_INTERVAL)
        wait_until(lambda: len(switches.created) == 2)
        assert status(client)["error"] == HANDSHAKE_TIMED_OUT
        switches.connect(OTHER_SWITCH)
        wait_until(lambda: status(client)["error"] is None)


def test_player_is_null_once_the_switch_is_not_connected(
    *, connected: ApiClient, switches: Switches
) -> None:
    switches.crash(HANDSHAKE_TIMED_OUT)
    assert status(connected)["player"] is None


def test_adapter_address_is_null_without_a_controller(connected: ApiClient) -> None:
    body = connected.post("/api/disconnect").json()
    assert body["bluetooth"]["adapter_address"] is None


def test_switch_address_is_in_upper_case(api: StartApi) -> None:
    with api() as client:
        response = client.post(
            "/api/reconnect", json={"switch_address": PAIRED_SWITCH.lower()}
        )
    assert response.json()["switch_address"] == PAIRED_SWITCH


def test_status_without_bluetoothd_has_no_bluetooth_state(
    *, api: StartApi, switches: Switches
) -> None:
    switches.bluetoothd_available = False
    with api() as client:
        body = status(client)
    assert body["bluetooth"] is None
