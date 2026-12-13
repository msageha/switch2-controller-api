"""
API を公開の入口 (HTTP) から、本物の middleware・Controller を通して呼ぶ準備。

API の lifespan (Controller の起動と停止) は、uvicorn を通さずに直接開く (uvicorn で起動する形は test_service.py)。
Bluetooth の向こう側の偽物は support.py にある。
"""

import asyncio
import os
import socket
import threading
from collections.abc import Generator
from contextlib import contextmanager
from pathlib import Path
from typing import NoReturn

import dbus
import pytest

import switch2_controller_api.controller
import switch2_controller_api.mgmt
from switch2_controller_api.main import app
from switch2_controller_api.settings import Settings, settings
from tests.support import (
    NOTIFY_SOCKET_NAME,
    PAIRED_SWITCH,
    ApiClient,
    Clock,
    FakeBus,
    FakeLinkKeyEvents,
    FakeManagement,
    FakeNuxbt,
    StartApi,
    Switches,
    status,
    wait_until,
)


class _ApiExited(BaseException):
    """API の process の終了を試みた thread を終える。API のコードの except Exception に捕まらないよう BaseException にする。"""


@pytest.fixture(autouse=True)
def exits(monkeypatch: pytest.MonkeyPatch) -> Generator[list[int]]:
    """
    API の process の終了 (``os._exit``) の終了コード。

    API はテストと同じ process で動くので、終了する代わりに終了コードを記録し、本物の終了と同じく、終了しようとした thread
    に続きを実行させない (``_ApiExited`` で thread を終える)。終了コードが残ったテストは失敗にする (終了を確かめるテストは、
    確かめた後に消す)。
    """
    codes: list[int] = []

    def record_exit(code: int) -> NoReturn:
        codes.append(code)
        raise _ApiExited(code)

    handle_thread_exception = threading.excepthook

    def ignore_api_exit(args: threading.ExceptHookArgs) -> None:
        # 終了で thread が終わったことは、処理されなかった例外として報告しない
        if not isinstance(args.exc_value, _ApiExited):
            handle_thread_exception(args)

    monkeypatch.setattr(os, "_exit", record_exit)
    monkeypatch.setattr(threading, "excepthook", ignore_api_exit)
    yield codes
    assert codes == [], "the API exited; see the captured log for the reason"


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


@pytest.fixture
def api_settings(*, monkeypatch: pytest.MonkeyPatch, state_directory: Path) -> None:
    """API の設定を、テストを実行する環境の環境変数によらず既定値にし、再接続の対象を ``state_directory`` に残させる。"""
    for name, field in Settings.model_fields.items():
        monkeypatch.setattr(settings, name, field.default)
    monkeypatch.setattr(settings, "state_directory", state_directory)


@pytest.fixture
def switches(monkeypatch: pytest.MonkeyPatch) -> Switches:
    world = Switches(clock=Clock())

    def create_nuxbt(**_: object) -> FakeNuxbt:
        world.nuxbt = FakeNuxbt(world)
        return world.nuxbt

    monkeypatch.setattr(switch2_controller_api.controller, "Nuxbt", create_nuxbt)
    monkeypatch.setattr(switch2_controller_api.mgmt, "LinkKeyEvents", FakeLinkKeyEvents)
    management = FakeManagement(world)
    monkeypatch.setattr(
        switch2_controller_api.mgmt, "disconnect", management.disconnect
    )
    monkeypatch.setattr(
        switch2_controller_api.mgmt, "load_link_key", management.load_link_key
    )
    monkeypatch.setattr(switch2_controller_api.controller, "time", world.clock)
    monkeypatch.setattr(dbus, "SystemBus", lambda **_: FakeBus(world))
    return world


@pytest.fixture
def state_directory(tmp_path: Path) -> Path:
    directory = tmp_path / "state"
    directory.mkdir()
    return directory


@pytest.fixture
def api(
    *, monkeypatch: pytest.MonkeyPatch, switches: Switches, api_settings: None
) -> StartApi:
    """API を起動する context manager を返す。キーワード引数で設定を変える。続けて 2 回使うと、API が起動し直したときを確かめられる。"""

    @contextmanager
    def start(**setting_values: object) -> Generator[ApiClient]:
        for name, value in setting_values.items():
            monkeypatch.setattr(settings, name, value)
        with asyncio.Runner() as runner:
            lifespan = app.router.lifespan_context(app)
            runner.run(lifespan.__aenter__())
            client = ApiClient(runner)
            try:
                yield client
            finally:
                client.close()
                runner.run(lifespan.__aexit__(None, None, None))

    return start


@pytest.fixture
def connected(*, api: StartApi, switches: Switches) -> Generator[ApiClient]:
    """ペアリングで Switch 2 と接続した API。偽の MGMT は link key を知らせないので、API は対象の key を持たない。"""
    with api() as client:
        assert client.post("/api/pair").status_code == 202
        switches.connect(PAIRED_SWITCH)
        wait_until(lambda: status(client)["switch_address"] == PAIRED_SWITCH)
        yield client
