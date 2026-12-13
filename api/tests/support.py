"""
テストが使う偽物と補助関数 (fixture は conftest.py)。

Bluetooth の向こう側は、テストから制御できないので境界で偽物にする。

- nuxbt が起動する process (command manager・ペアリングを承認する agent・共有の state を持つ Manager・Bluetooth で Switch と
  話す controller の process): ``FakeNuxbt`` は process を起動せず、command manager への命令を ``_CommandManager`` が受け取る。
  API の process で動く nuxbt (``Nuxbt`` の method と、この API の差し替え) は本物を使う。Switch の接続・controller の process の
  終了・入力の完了は、テストが ``Switches`` から起こす
- bluetoothd (D-Bus の BlueZ): ``FakeBus`` (``dbus.SystemBus`` の代わり) が ``Switches`` の BlueZ の状態を返す
- kernel の Bluetooth の管理 interface (MGMT): ``FakeLinkKeyEvents`` は link key の変化を知らせない (ペアリングした Switch
  の key も受け取らない)。``FakeManagement`` は Switch との接続を切ると、``Switches`` の BlueZ の状態でもその機器を切断した
  ことにする
- API の process の終了 (``os._exit``): conftest.py の ``exits`` fixture が記録する
- API が通知を送る systemd: ``FakeSystemd`` が受け取る
- Controller が経過を測る時計: ``Clock``。テストが進めたときだけ進む
"""

import asyncio
import errno
import select
import socket
import threading
import time
from collections.abc import AsyncIterator, Callable, Iterator, MutableMapping
from contextlib import AbstractContextManager
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any, Protocol, cast, override

import dbus.exceptions
import httpx
import pytest
from nuxbt.controller.input import InputParser
from nuxbt.nuxbt import NuxbtCommands

from switch2_controller_api.main import app
from switch2_controller_api.mgmt import LinkKey, LinkKeyEvent
from switch2_controller_api.nuxbt_patches import Nuxbt

ADAPTER_PATH = "/org/bluez/hci0"
ADAPTER_ADDRESS = "01:02:03:04:05:06"
# Host の検査を通る、API の URL
BASE_URL = "http://127.0.0.1:8000"
# Switch 2 のように、BlueZ が link key を保存していない Switch
PAIRED_SWITCH = "AA:BB:CC:DD:EE:FF"
OTHER_SWITCH = "11:22:33:44:55:66"
# BlueZ が link key を保存している (Bonded) Switch
BONDED_SWITCH = "77:88:99:AA:BB:CC"
# テストの API が使う RETRY_INTERVAL (設定の既定値)
RETRY_INTERVAL = 60
# README「入力」の、API のボタン・スティックの名前と、macro に書く同じ入力の名前 (README は同じ順に並べる)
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
# D-Bus の呼び出しの既定の timeout (dbus-python)
_DBUS_DEFAULT_TIMEOUT = 25.0
# API が controller を作り終えるのを待ち続ける退行でも、テストが止まらずに失敗するまでの秒数と、そのときに置く理由
_GIVE_UP_AFTER = 5.0
_GAVE_UP = "the test gave up waiting"


class _StartController(Protocol):
    """
    controller の process の state (nuxbt の state の dict) を作る関数。

    引数は、nuxbt の共有の state・controller の index・すぐに再接続か待ち受けを始める controller の state。
    """

    def __call__(
        self,
        *,
        states: MutableMapping[int, dict[str, object]],
        index: int,
        state: dict[str, object],
    ) -> None: ...


class Clock:
    """Controller が使う ``time`` (``monotonic`` と ``sleep``)。テストが進めたときと、Controller が sleep したときだけ進む。"""

    def __init__(self) -> None:
        # 実時間の monotonic から始めると、時刻と経過時間が浮動小数点の丸めで整数の秒からずれ、再試行の時刻の境界で比べられ
        # ないことがある。0 から始めると、整数の秒を足した時刻もその差も丸められない
        self._now = 0.0

    def monotonic(self) -> float:
        return self._now

    def sleep(self, seconds: float) -> None:
        self.advance(seconds)

    def advance(self, seconds: float) -> None:
        self._now += seconds


@dataclass
class Switches:
    """テストが決める Bluetooth の向こう側 (Switch と BlueZ) の状態と、nuxbt に届いたもの。"""

    clock: Clock
    # BlueZ が知っている Switch の address と、その Paired・Bonded・Connected
    devices: dict[str, dict[str, bool]] = field(default_factory=dict)
    # False なら、bluetoothd への問い合わせはすぐに失敗する (bluetoothd が動いていない)
    bluetoothd_available: bool = True
    # True なら、bluetoothd は応答せず、問い合わせは timeout まで待ってから失敗する
    bluetoothd_hangs: bool = False
    adapter_available: bool = True
    # True なら、ペアリングを承認する nuxbt の agent は、BlueZ に登録する前に終わる
    agent_exits_before_registering: bool = False
    # D-Bus に接続した回数 (bluetoothd に問い合わせた回数)
    bus_connections: int = 0
    # nuxbt に作らせた controller ごとの、こちらから再接続する相手 (待ち受けなら None)
    created: list[str | None] = field(default_factory=list)
    # nuxbt に送った入力
    sent: list[str] = field(default_factory=list)
    nuxbt: "FakeNuxbt | None" = None
    # 次に作る controller の始まり方。None なら、すぐに再接続か待ち受けを始める
    next_start: _StartController | None = None

    def connect(self, address: str) -> None:
        """今の controller に ``address`` の Switch が接続し、player 1 を割り当てる。"""
        controller = self._controller_state()
        controller.setdefault("first_connection", address)
        controller.update(state="connected", last_connection=address, player_number=1)

    def lose_connection(self) -> None:
        """
        今の controller と Switch の接続が切れ、nuxbt が同じ process で再接続を始める (nuxbt は切断を検知するたびに接続の番号を
        進める)。
        """
        controller = self._controller_state()
        controller.update(
            state="reconnecting",
            connection=cast("int", controller.get("connection", 0)) + 1,
        )

    def listen(self) -> None:
        """今の controller が、Switch からの接続の待ち受けに移る (nuxbt は再接続に失敗すると待ち受ける)。"""
        self._controller_state()["state"] = "connecting"

    def crash(self, error: str) -> None:
        """今の controller の process が例外で終わり、理由として ``error`` を残す。"""
        self._controller_state().update(state="crashed", errors=error)

    def kill_controller_process(self) -> None:
        """今の controller の process が signal で終わる。nuxbt は state を書き換えないので、接続していれば connected のまま。"""
        self._controller_state()["pid"] = _NO_PROCESS

    def next_controller_fails(self, error: str) -> None:
        """
        次に作る controller の process は、作る途中で例外で終わり、理由として ``error`` を残す。

        nuxbt の run() が例外で終わるときと同じく、crashed と理由を別々に書く。
        """

        def start(
            *,
            states: MutableMapping[int, dict[str, object]],
            index: int,
            state: dict[str, object],
        ) -> None:
            controller = {**state, "state": "crashed"}
            states[index] = controller
            timer = threading.Timer(0.2, controller.update, kwargs={"errors": error})
            timer.daemon = True
            timer.start()

        self.next_start = start

    def next_controller_connects_while_initializing(self, address: str) -> None:
        """
        次に作る controller の process は、initializing から reconnecting を経ずに ``address`` の Switch へ接続する
        (API が reconnecting を見る前に接続を終えた場合)。
        """

        def start(
            *,
            states: MutableMapping[int, dict[str, object]],
            index: int,
            state: dict[str, object],
        ) -> None:
            controller = {**state, "state": "initializing"}
            states[index] = controller

            def connect() -> None:
                time.sleep(0.2)
                controller.update(
                    state="connected", last_connection=address, player_number=1
                )

            threading.Thread(target=connect, daemon=True).start()
            _crash_later(controller)

        self.next_start = start

    def next_controller_exits_while_initializing(self) -> None:
        """次に作る controller の process は、initializing のまま signal で終わる (nuxbt は state を書き換えない)。"""

        def start(
            *,
            states: MutableMapping[int, dict[str, object]],
            index: int,
            state: dict[str, object],
        ) -> None:
            controller = {**state, "state": "initializing", "pid": _NO_PROCESS}
            states[index] = controller
            _crash_later(controller)

        self.next_start = start

    def command_manager_exits_before_creating(self) -> None:
        """nuxbt の command manager は、次の controller の state を作る前に終わる。"""

        def start(
            *,
            states: MutableMapping[int, dict[str, object]],
            index: int,
            state: dict[str, object],
        ) -> None:
            assert self.nuxbt is not None
            self.nuxbt.controllers.alive = False
            # 待ち続ける退行でも待ちを解けるよう、少し後に crashed の state を置く
            timer = threading.Timer(
                _GIVE_UP_AFTER,
                states.__setitem__,
                (index, {**state, "state": "crashed", "errors": _GAVE_UP}),
            )
            timer.daemon = True
            timer.start()

        self.next_start = start

    def finish(self, macro_id: str) -> None:
        """今の controller が ``macro_id`` の入力を実行し終える。"""
        self._controller_state()["finished_input"] = (macro_id, self.clock.monotonic())

    def managed_objects(self) -> dict[str, dict[str, dict[str, object]]]:
        objects: dict[str, dict[str, dict[str, object]]] = {}
        if self.adapter_available:
            objects[ADAPTER_PATH] = {"org.bluez.Adapter1": {"Address": ADAPTER_ADDRESS}}
        for address, properties in self.devices.items():
            path = f"{ADAPTER_PATH}/dev_{address.replace(':', '_')}"
            objects[path] = {"org.bluez.Device1": {"Address": address, **properties}}
        return objects

    def _controller_state(self) -> dict[str, object]:
        assert self.nuxbt is not None
        assert self.nuxbt.state, "no controller exists"
        return cast("dict[str, object]", self.nuxbt.state[max(self.nuxbt.state)])


class FakeNuxbt(Nuxbt):
    """process を起動しない ``Nuxbt``。command manager への命令は ``_CommandManager`` が受け取る。"""

    # 常駐の process (command manager・agent・共有の state を持つ Manager) の偽物
    controllers: "FakeProcess"
    agent_process: "FakeProcess"
    manager_state: "FakeSharedState"

    def __init__(self, switches: Switches) -> None:
        # 本物の __init__ は command manager・agent・Manager の process を起動するので呼ばず、API の process の nuxbt が
        # 使う属性だけを用意する。常駐の process は、テストが alive を False にすると終わったことになる
        self._switches = switches
        self.manager_state = FakeSharedState()
        self.task_queue = _CommandManager(switches, state=self.manager_state)
        self._controller_lock = threading.Lock()
        self._controller_counter = 0
        self._adapters_in_use: dict[str, int] = {}
        self._controller_adapter_lookup: dict[int, str] = {}
        self.controllers = FakeProcess()
        self.agent_process = FakeProcess()

    @override
    def wait_for_agent(self) -> None:
        """agent の process も起動しないので、BlueZ への登録を終えたものとして扱う。登録の前に終わる agent は、本物と同じく待つ。"""
        if self._switches.agent_exits_before_registering:
            self.agent_process.alive = False
            super().wait_for_agent()


class FakeSharedState(MutableMapping[int, dict[str, object]]):
    """
    共有の state を持つ Manager の dict の偽物。alive を False にすると、Manager の process が終わった後と同じく、
    どの要求も失敗する。
    """

    def __init__(self) -> None:
        self.alive = True
        self._data: dict[int, dict[str, object]] = {}

    def _reach(self) -> dict[int, dict[str, object]]:
        if not self.alive:
            raise BrokenPipeError(errno.EPIPE, "the state manager exited")
        return self._data

    @override
    def __getitem__(self, index: int) -> dict[str, object]:
        return self._reach()[index]

    @override
    def __setitem__(self, index: int, value: dict[str, object]) -> None:
        self._reach()[index] = value

    @override
    def __delitem__(self, index: int) -> None:
        del self._reach()[index]

    @override
    def __iter__(self) -> Iterator[int]:
        return iter(self._reach())

    @override
    def __len__(self) -> int:
        return len(self._reach())


class _CommandManager:
    """nuxbt の command manager と controller の process の偽物。nuxbt が送った命令を、届いたときに実行する。"""

    def __init__(
        self, switches: Switches, *, state: MutableMapping[int, dict[str, object]]
    ) -> None:
        self._switches = switches
        self._state = state

    def put(self, message: dict[str, Any]) -> None:
        arguments = message["arguments"]
        index = arguments["controller_index"]
        match message["command"]:
            case NuxbtCommands.CREATE_CONTROLLER:
                reconnect_address = arguments["reconnect_address"]
                self._switches.created.append(reconnect_address)
                # controller の process は、再接続の相手があればこちらから接続し、無ければ待ち受ける
                state = {
                    "state": "reconnecting" if reconnect_address else "connecting",
                    "errors": False,
                    "adapter_path": arguments["adapter_path"],
                    "last_connection": None,
                }
                start, self._switches.next_start = self._switches.next_start, None
                if start is None:
                    self._state[index] = state
                else:
                    start(states=self._state, index=index, state=state)
            case NuxbtCommands.INPUT_MACRO:
                self._switches.sent.append(arguments["macro"])
            case NuxbtCommands.REMOVE_CONTROLLER:
                self._state.pop(index, None)
            case command:
                raise NotImplementedError(command)


class FakeProcess:
    def __init__(self) -> None:
        self.alive = True

    def is_alive(self) -> bool:
        return self.alive


# 終わった process の pid。pid は /proc/sys/kernel/pid_max より小さいので、pid_max の process は無い
_NO_PROCESS = int(Path("/proc/sys/kernel/pid_max").read_text())


def _crash_later(state: dict[str, object]) -> None:
    """
    API が controller を作り終えるのを待ち続ける退行でもテストが止まらないよう、少し後に controller を crashed にする
    (crashed になれば、nuxbt の元の待ちも終わる)。
    """
    timer = threading.Timer(
        _GIVE_UP_AFTER, state.update, kwargs={"state": "crashed", "errors": _GAVE_UP}
    )
    timer.daemon = True
    timer.start()


class FakeLinkKeyEvents:
    """``LinkKeyEvents`` の偽物。kernel は link key の変化を知らせず、iterator は close まで待ってから終わる。"""

    def __init__(self) -> None:
        self._closed = threading.Event()

    def __iter__(self) -> Iterator[LinkKeyEvent]:
        self._closed.wait()
        yield from ()

    def close(self) -> None:
        self._closed.set()


class FakeManagement:
    """``disconnect`` と ``load_link_key`` の偽物。偽の Switch は認証を求めないので、受け取った link key は使わない。"""

    def __init__(self, switches: Switches) -> None:
        self._switches = switches

    def disconnect(self, _adapter_index: int, *, address: str) -> None:
        if address in self._switches.devices:
            self._switches.devices[address]["Connected"] = False

    def load_link_key(self, _adapter_index: int, *, address: str, key: LinkKey) -> None:
        pass


class FakeBus:
    """
    ``dbus.SystemBus`` の偽物。ObjectManager の GetManagedObjects に、``Switches`` の BlueZ の状態を返す。

    bluetoothd が応答しないときは dbus-python と同じく、呼び出しは timeout まで待ってから失敗する。
    """

    def __init__(self, switches: Switches) -> None:
        switches.bus_connections += 1
        if not switches.bluetoothd_available:
            raise dbus.exceptions.DBusException(
                "org.freedesktop.DBus.Error.ServiceUnknown: bluetoothd is not running"
            )
        self._switches = switches

    def call_blocking(  # noqa: PLR0917 - 偽物にする dbus-python の method の呼び出し規約
        self,
        _bus_name: str,
        _object_path: str,
        _dbus_interface: str,
        method: str,
        _signature: str,
        _args: tuple[object, ...],
        timeout: float = _DBUS_DEFAULT_TIMEOUT,
    ) -> dict[str, dict[str, dict[str, object]]]:
        assert method == "GetManagedObjects"
        if self._switches.bluetoothd_hangs:
            time.sleep(timeout)
            raise dbus.exceptions.DBusException(
                "org.freedesktop.DBus.Error.NoReply: bluetoothd does not answer"
            )
        return self._switches.managed_objects()

    def close(self) -> None:
        pass


class ApiClient:
    """
    API に HTTP の要求を送る。

    uvicorn と同じく、API の event loop を main thread で動かす (Controller は nuxbt の process を fork するあいだ、
    main thread でしか変えられない signal の handler を変える)。要求ごとに、その event loop で処理させる。
    """

    def __init__(self, runner: asyncio.Runner) -> None:
        self._runner = runner
        self._client = httpx.AsyncClient(
            transport=httpx.ASGITransport(app=app), base_url=BASE_URL
        )

    def get(self, url: str, *, headers: dict[str, str] | None = None) -> httpx.Response:
        return self._runner.run(self._client.get(url, headers=headers))

    def post(
        self,
        url: str,
        *,
        json: object = None,
        content: str | bytes | AsyncIterator[bytes] | None = None,
        headers: dict[str, str] | None = None,
    ) -> httpx.Response:
        return self._runner.run(
            self._client.post(url, json=json, content=content, headers=headers)
        )

    def close(self) -> None:
        self._runner.run(self._client.aclose())


# conftest.py の api fixture が返す、API を起動する context manager
type StartApi = Callable[..., AbstractContextManager[ApiClient]]
# conftest.py の start_fresh_api・start_connected_api fixture が返す、API と偽物の状態を新しく作る context manager
type StartFreshApi = Callable[..., AbstractContextManager[tuple[ApiClient, Switches]]]
type StartConnectedApi = Callable[
    [], AbstractContextManager[tuple[ApiClient, Switches]]
]


def status(client: ApiClient) -> dict[str, Any]:
    response = client.get("/api/status")
    assert response.status_code == 200
    return cast("dict[str, Any]", response.json())


def wait_until(condition: Callable[[], bool], *, timeout: float = 10.0) -> None:
    """``condition`` が成り立つまで待つ。Controller は Switch の状態を 1 秒ごとに見る。"""
    deadline = time.monotonic() + timeout
    while not condition():
        if time.monotonic() > deadline:
            pytest.fail(f"the condition did not hold within {timeout}s")
        time.sleep(0.05)


class FakeSystemd:
    """
    systemd の、通知 (sd_notify) を受け取る側。``path`` で受け取り、``close`` まで受け取り続ける。

    受け取られずに積まれた通知が上限 (Linux の net.unix.max_dgram_qlen) を超えると、API の送信は待たされる。本物の systemd
    と同じく、テストが読むかによらず受け取り続け、API を止めない。
    """

    def __init__(self, path: Path) -> None:
        self._path = path
        self._socket = socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM)
        self._socket.bind(str(path))
        self._socket.settimeout(0)
        self._lock = threading.Lock()
        self._unread: list[bytes] = []
        self._closed = threading.Event()
        self._receiver = threading.Thread(
            target=self._receive_continuously, daemon=True
        )
        self._receiver.start()

    def take_notifications(self) -> list[bytes]:
        """API が送り、まだ取り出していない通知を、送られた順に取り出す。呼ぶ前に送られた通知は全て含む。"""
        with self._lock:
            self._receive_queued()
            notifications, self._unread = self._unread, []
        return notifications

    def close(self) -> None:
        """受け取りをやめて socket を消す。この後、API の送信は失敗する。"""
        self._closed.set()
        self._receiver.join()
        self._socket.close()
        self._path.unlink(missing_ok=True)

    def _receive_continuously(self) -> None:
        arrivals = select.poll()
        arrivals.register(self._socket, select.POLLIN)
        while not self._closed.is_set():
            # close を待つため、通知が無くても 100 ms ごとに戻る
            if arrivals.poll(100):
                with self._lock:
                    self._receive_queued()

    def _receive_queued(self) -> None:
        while True:
            try:
                self._unread.append(self._socket.recv(4096))
            except BlockingIOError:
                return


def wait_for_one_check(systemd: FakeSystemd) -> None:
    """
    呼んだ後に Controller が Switch の状態を見始め、見終えるまで待つ。

    Controller は状態を見るたびに systemd へ WATCHDOG=1 を送る。呼んだときに途中だった周期の通知を除くため、2 回目を待つ。
    """
    systemd.take_notifications()
    watchdogs = 0

    def received_second_watchdog() -> bool:
        nonlocal watchdogs
        watchdogs += systemd.take_notifications().count(b"WATCHDOG=1")
        return watchdogs >= 2

    wait_until(received_second_watchdog)


def executed_steps(*sent: str) -> list[tuple[frozenset[str], float]]:
    """
    nuxbt に送った順の入力を controller の process と同じく nuxbt の parser に積み、実行する行 (押している入力と秒数)。

    行は nuxbt と同じく半角空白で区切り、最後の語から末尾の 1 文字 (s) を除いて秒数として読む。nuxbt は 1 行の入力を順に
    当てるので、同じスティックが 2 つあれば後の値になる。それに合わせ、スティックは後の値だけを残す。
    """
    parser = InputParser(protocol=None)
    for macro in sent:
        parser.buffer_macro(macro, "macro")
    steps: list[tuple[frozenset[str], float]] = []
    for body, _ in parser.macro_buffer:
        for line in parser.parse_macro(body):
            *names, seconds = line.strip(" ").split(" ")
            inputs = {name.split("@")[0]: name for name in names}
            steps.append((frozenset(inputs.values()), float(seconds[:-1])))
    return steps
