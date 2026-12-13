"""
systemd の service として動かす API (README「デプロイ」): uvicorn で起動したときの起動の通知と要求への応答、watchdog
への通知、nuxbt の process が終わったときの終了。
"""

import asyncio
import socket
from collections.abc import Callable, Generator
from pathlib import Path

import httpx
import pytest
import uvicorn

from switch2_controller_api.main import app
from tests.support import (
    PAIRED_SWITCH,
    RETRY_INTERVAL,
    FakeNuxbt,
    FakeProcess,
    FakeSharedState,
    StartApi,
    Switches,
    pass_one_check,
    wait_until,
)

# systemd が通知を受け取る socket の、tmp_path の下の名前
NOTIFY_SOCKET_NAME = "notify"


@pytest.fixture
def notify_socket(
    *, monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> Generator[socket.socket]:
    """systemd が service に渡す通知の socket (環境変数 NOTIFY_SOCKET) の、systemd の側。"""
    path = tmp_path / NOTIFY_SOCKET_NAME
    with socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM) as receiver:
        receiver.bind(str(path))
        # 届いた通知だけを、待たずに読む
        receiver.settimeout(0)
        monkeypatch.setenv("NOTIFY_SOCKET", str(path))
        yield receiver


def _notifications(receiver: socket.socket) -> list[bytes]:
    notifications = []
    while True:
        try:
            notifications.append(receiver.recv(4096))
        except BlockingIOError:
            return notifications


async def _get_from_uvicorn(*paths: str) -> list[httpx.Response]:
    """unit と同じく uvicorn で API を起動し、``paths`` に GET を送ってから止める。"""
    server = uvicorn.Server(uvicorn.Config(app, log_config=None))
    with socket.socket() as listening:
        listening.bind(("127.0.0.1", 0))
        host, port = listening.getsockname()
        serving = asyncio.create_task(server.serve(sockets=[listening]))
        try:
            async with asyncio.timeout(10):
                while not server.started:
                    if serving.done():
                        pytest.fail("uvicorn stopped before serving")
                    await asyncio.sleep(0.01)
            async with httpx.AsyncClient(base_url=f"http://{host}:{port}") as client:
                return [await client.get(path) for path in paths]
        finally:
            server.should_exit = True
            await serving


def test_api_started_by_uvicorn_tells_systemd_it_is_ready_and_answers_requests(
    *, switches: Switches, api_settings: None, notify_socket: socket.socket
) -> None:
    health, status = asyncio.run(_get_from_uvicorn("/api/health", "/api/status"))
    assert b"READY=1" in _notifications(notify_socket)
    assert health.status_code == 200
    assert status.status_code == 200


def test_api_whose_agent_exits_before_registering_with_bluez_does_not_start(
    *, api: StartApi, switches: Switches, notify_socket: socket.socket
) -> None:
    switches.agent_exits_before_registering = True
    with pytest.raises(Exception, match="agent"), api():
        pass
    assert b"READY=1" not in _notifications(notify_socket)


def test_api_keeps_telling_the_systemd_watchdog_that_it_is_alive(
    *, api: StartApi, switches: Switches, notify_socket: socket.socket
) -> None:
    notifications: list[bytes] = []

    def notified_twice() -> bool:
        notifications.extend(_notifications(notify_socket))
        return notifications.count(b"WATCHDOG=1") >= 2

    with api():
        wait_until(notified_twice)


@pytest.mark.parametrize(
    "process",
    [
        pytest.param(lambda nuxbt: nuxbt.controllers, id="command manager"),
        pytest.param(lambda nuxbt: nuxbt.agent_process, id="agent"),
        pytest.param(lambda nuxbt: nuxbt.manager_state, id="state manager"),
    ],
)
def test_api_exits_with_an_error_when_a_nuxbt_process_exits(
    *,
    api: StartApi,
    switches: Switches,
    exits: list[int],
    process: Callable[[FakeNuxbt], FakeProcess | FakeSharedState],
) -> None:
    with api():
        assert switches.nuxbt is not None
        process(switches.nuxbt).alive = False
        wait_until(lambda: exits == [1])
    exits.clear()


def test_reconnecting_continues_while_systemd_does_not_take_notifications(
    *, api: StartApi, switches: Switches, notify_socket: socket.socket, tmp_path: Path
) -> None:
    with api(switch_address=PAIRED_SWITCH):
        wait_until(lambda: switches.created == [None])
        # 通知の socket が無くなり、Controller は次の周期に watchdog への通知を送れない
        notify_socket.close()
        (tmp_path / NOTIFY_SOCKET_NAME).unlink()
        pass_one_check()
        switches.crash("RuntimeError: cannot create a Bluetooth socket")
        switches.clock.advance(RETRY_INTERVAL)
        wait_until(lambda: switches.created == [None, None])
