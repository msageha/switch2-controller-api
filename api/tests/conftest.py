"""
API を公開の入口 (HTTP) から、本物の middleware・Controller を通して呼ぶ準備。

API の lifespan (Controller の起動と停止) は、uvicorn を通さずに直接開く (uvicorn で起動する形は test_service.py)。
Bluetooth の向こう側の偽物は support.py にある。
"""

import asyncio
import os
import tempfile
import threading
from collections.abc import Generator
from contextlib import AbstractContextManager, contextmanager
from pathlib import Path
from typing import NoReturn

import dbus
import hypothesis
import pytest

import switch2_controller_api.controller
import switch2_controller_api.mgmt
from switch2_controller_api.main import app
from switch2_controller_api.settings import Settings, settings
from tests.support import (
    PAIRED_SWITCH,
    ApiClient,
    Clock,
    FakeBus,
    FakeLinkKeyEvents,
    FakeManagement,
    FakeNuxbt,
    FakeSystemd,
    StartApi,
    StartConnectedApi,
    StartFreshApi,
    Switches,
    status,
    wait_until,
)

# property-based のテストは入力ごとに API の thread と event loop を起動し、その時間は負荷で大きく揺れるので、1 つの入力に
# かかった時間では失敗させない。失敗した入力は、出力された blob を @reproduce_failure に渡して再現する。
# CI では Hypothesis が組み込みの ci profile (同じ設定に加え、入力の生成を固定し、失敗を database に残さない) を使うので、
# 手元で使う default profile だけを置き換える。CI で生成を固定しないと、変更と無関係に失敗することがある
hypothesis.settings.register_profile("default", deadline=None, print_blob=True)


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
def systemd(
    *, monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> Generator[FakeSystemd]:
    """API に通知の socket (環境変数 NOTIFY_SOCKET) を渡した systemd。"""
    path = tmp_path / "notify"
    fake = FakeSystemd(path)
    monkeypatch.setenv("NOTIFY_SOCKET", str(path))
    yield fake
    fake.close()


@pytest.fixture
def api_settings(*, monkeypatch: pytest.MonkeyPatch, state_directory: Path) -> None:
    """API の設定を、テストを実行する環境の環境変数によらず既定値にし、再接続の対象を ``state_directory`` に残させる。"""
    _use_default_settings(monkeypatch, state_directory=state_directory)


def _use_default_settings(
    monkeypatch: pytest.MonkeyPatch, *, state_directory: Path
) -> None:
    for name, field in Settings.model_fields.items():
        monkeypatch.setattr(settings, name, field.default)
    monkeypatch.setattr(settings, "state_directory", state_directory)


@pytest.fixture
def switches(monkeypatch: pytest.MonkeyPatch) -> Switches:
    return _install_fakes(monkeypatch)


def _install_fakes(monkeypatch: pytest.MonkeyPatch) -> Switches:
    """Bluetooth の向こう側と時計を偽物にし、その状態を返す。"""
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
    *,
    monkeypatch: pytest.MonkeyPatch,
    switches: Switches,
    api_settings: None,
    systemd: FakeSystemd,
) -> StartApi:
    """
    API を起動する context manager を返す。キーワード引数で設定を変える。続けて 2 回使うと、API が起動し直したときを確かめられる。

    API は本番と同じく systemd の下で動き、``systemd`` は API が止まるまで通知を受け取る。
    """

    def start(**setting_values: object) -> AbstractContextManager[ApiClient]:
        return _running_api(monkeypatch, **setting_values)

    return start


@contextmanager
def _running_api(
    monkeypatch: pytest.MonkeyPatch, **setting_values: object
) -> Generator[ApiClient]:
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


@pytest.fixture
def connected(*, api: StartApi, switches: Switches) -> Generator[ApiClient]:
    """ペアリングで Switch 2 と接続した API。偽の MGMT は link key を知らせないので、API は対象の key を持たない。"""
    with api() as client:
        _pair_with_switch_2(client, switches=switches)
        yield client


def _pair_with_switch_2(client: ApiClient, *, switches: Switches) -> None:
    assert client.post("/api/pair").status_code == 202
    switches.connect(PAIRED_SWITCH)
    wait_until(lambda: status(client)["switch_address"] == PAIRED_SWITCH)


@contextmanager
def _fresh_api(**setting_values: object) -> Generator[tuple[ApiClient, Switches]]:
    """
    新しい偽物・既定の設定・state directory で API を起動する。キーワード引数で設定を変える。

    ``api`` と違い systemd の下では動かさない。確かめるのは入力の検査で systemd への通知は関わらず、入力ごとに偽の systemd を
    起動して止めると、その時間がテストの大半を占める。
    """
    with (
        pytest.MonkeyPatch.context() as monkeypatch,
        tempfile.TemporaryDirectory() as state_directory,
    ):
        switches = _install_fakes(monkeypatch)
        _use_default_settings(monkeypatch, state_directory=Path(state_directory))
        with _running_api(monkeypatch, **setting_values) as client:
            yield client, switches


# property-based のテストは、生成した入力ごとに、前の入力が残した状態 (偽の Switch に起きたこと・実行を待つ入力) の無い
# API を使う。function scope の fixture は入力の間で作り直されないので、呼ぶたびに作り直す関数を session scope で渡す
@pytest.fixture(scope="session")
def start_fresh_api() -> StartFreshApi:
    """``api`` と同じく API を起動する context manager を、呼ぶたびに新しい偽物・設定・state directory で作る。"""
    return _fresh_api


@pytest.fixture(scope="session")
def start_connected_api() -> StartConnectedApi:
    """``connected`` と同じく Switch 2 と接続した API を、呼ぶたびに新しい偽物・設定・state directory で起動する。"""

    @contextmanager
    def start() -> Generator[tuple[ApiClient, Switches]]:
        with _fresh_api() as (client, switches):
            _pair_with_switch_2(client, switches=switches)
            yield client, switches

    return start
