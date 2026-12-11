"""nuxbt で Pro Controller を模し、Switch 2 との接続と入力を受け持つ。

nuxbt の API は multiprocessing の Manager の proxy を共有するので、呼び出しは 1 つの lock で直列化する。
"""

import atexit
import functools
import logging
import os
import signal
import socket
import threading
import time
import types
from collections.abc import MutableMapping
from dataclasses import dataclass
from enum import StrEnum
from typing import Any

import dbus
import dbus.exceptions
import dbus.mainloop.glib
import nuxbt
import nuxbt.controller.input
import nuxbt.controller.server
import nuxbt.nuxbt
from gi.repository import GLib
from nuxbt import PRO_CONTROLLER, Nuxbt
from nuxbt.agent import (
    AGENT_MANAGER_INTERFACE,
    BLUEZ_OBJECT_PATH,
    SERVICE_NAME,
    BlueZAgent,
)

from switch2_controller_api.macro import release_macro

logger = logging.getLogger(__name__)

_AGENT_PATH = "/org/bluez/nuxbt_agent"
_ADAPTER_INTERFACE = "org.bluez.Adapter1"
_DEVICE_INTERFACE = "org.bluez.Device1"
# nuxbt の reconnect() は PSM 17 と 19 へ順に L2CAP で接続し、kernel は応答の無い L2CAP の接続を 40 秒で打ち切る
# (L2CAP_CONN_TIMEOUT)。接続した後の handshake の待ちには期限が無い。reconnect() 1 回分 (2 本分) より長く reconnecting が
# 続いたら、止まったものとして controller を作り直す。切断の後の nuxbt は reconnect() を 2 回試すので、2 回目の途中で
# 作り直すことがあるが、作り直した controller が再接続か待ち受けを続ける
_RECONNECTING_TIMEOUT = 90.0
# controller の process は SIGTERM で sys.exit するので通常はすぐ終わる。待っても終わらなければ SIGKILL する
_PROCESS_EXIT_TIMEOUT = 5.0
# Switch が HID の L2CAP を接続してきてから、2 本目の接続と handshake (Switch が player 番号と振動を設定すると終わる) の
# 期限。通常は数秒で済む
_HANDSHAKE_TIMEOUT = 60.0
# bluetoothd は通常すぐ応答する。応答しないときに D-Bus の既定 (25 秒) まで待つと、/api/status の応答と、lock を持ったまま
# 行う再接続の判断がその間止まる
_BLUEZ_CALL_TIMEOUT = 2.0
# macro の先頭に付ける、受け付けたときの接続の番号の行。controller の process が外してから nuxbt に渡す
_CONNECTION_TAG = "#connection="
# 入力を捨てる指示。nuxbt の clear_macros の命令には接続の番号を付けられないので、番号を付けた macro の本体として送る。
# API が展開した macro は # で始まる行を含まないので、利用者の macro がこの指示になることは無い
_CLEAR_INPUT = "#clear"

# 以下の差し替えは nuxbt 3.3.8 の内部の作りに依存する。版を上げるときは、差し替えが今も効くかを確かめてからこの値を変える
_PATCHED_NUXBT_VERSION = "3.3.8"
if nuxbt.__version__ != _PATCHED_NUXBT_VERSION:
    raise RuntimeError(
        f"this API patches nuxbt {_PATCHED_NUXBT_VERSION} internals, but nuxbt {nuxbt.__version__} is installed"
    )


# nuxbt の既定 (DisplayYesNo) ではなく NoInputNoOutput で agent を登録し、Switch 2 とのペアリングを確認の手順の無い
# Just Works で済ませる。Nuxbt() は agent の process の target をこの module の global から引くので、生成より前に差し替える。
def _run_agent_loop() -> None:
    dbus.mainloop.glib.DBusGMainLoop(set_as_default=True)
    bus = dbus.SystemBus()
    _agent = BlueZAgent(bus, _AGENT_PATH)
    manager = dbus.Interface(
        bus.get_object(SERVICE_NAME, BLUEZ_OBJECT_PATH), AGENT_MANAGER_INTERFACE
    )
    manager.RegisterAgent(_AGENT_PATH, "NoInputNoOutput")
    manager.RequestDefaultAgent(_AGENT_PATH)
    GLib.MainLoop().run()


nuxbt.nuxbt.run_agent_loop = _run_agent_loop

# nuxbt (3.3.8 で確認) の controller の process は、接続を待つ間の watchdog を daemon でない thread で動かす。
# remove_controller の SIGTERM で main thread が終わっても process がその thread を待って残り、
# 残った process がアダプタを操作し続けるので、daemon thread にして SIGTERM で終わらせる。
nuxbt.controller.server.Thread = functools.partial(threading.Thread, daemon=True)

# ControllerServer は command manager の process で作られ、終了時に raw の HCI Reset を送る _on_exit を atexit に登録する。
# Python 3.13 から fork した子も終了時に atexit を実行するので、command manager が自分で終わると、作った controller の数だけ
# kernel と bluetoothd の知らない Reset がアダプタに届く。登録は作った ControllerServer も保持し続けるので、登録を外す。
_init_controller_server = nuxbt.controller.server.ControllerServer.__init__


def _init_controller_server_without_exit_reset(
    self: nuxbt.controller.server.ControllerServer, *args: object, **kwargs: object
) -> None:
    try:
        _init_controller_server(self, *args, **kwargs)
    finally:
        atexit.unregister(self._on_exit)


nuxbt.controller.server.ControllerServer.__init__ = (
    _init_controller_server_without_exit_reset
)


# nuxbt の connect() は、HID の 2 本の L2CAP を順に accept して handshake を終えるまで state を connecting のままにし、
# 1 本目を accept した後の待ちに期限が無い。Controller は link key の無い相手の待ち受け (connecting) を作り直さないので、
# Switch が接続を途中で止めると回復しない。1 本目の accept から期限を置き、過ぎたら controller の process を終える
# (Controller は crashed として作り直す)。accept した時刻は、connect() が使う socket の class を差し替えて残す。
class _AcceptRecordingSocket(socket.socket):
    # この process の今の待ち受けで、最初に accept した時刻。connect() は待ち受けを作り直すたびに listen する
    first_accepted_at: float | None = None

    def listen(self, *args: int) -> None:
        super().listen(*args)
        _AcceptRecordingSocket.first_accepted_at = None

    def accept(self) -> tuple[socket.socket, Any]:
        connection = super().accept()
        if _AcceptRecordingSocket.first_accepted_at is None:
            _AcceptRecordingSocket.first_accepted_at = time.monotonic()
        return connection


_socket_with_accept_time = types.ModuleType(socket.__name__)
vars(_socket_with_accept_time).update(vars(socket))
_socket_with_accept_time.socket = _AcceptRecordingSocket
nuxbt.controller.server.socket = _socket_with_accept_time

_connection_reset_watchdog = (
    nuxbt.controller.server.ControllerServer.connection_reset_watchdog
)


def _connection_reset_watchdog_with_handshake_deadline(
    self: nuxbt.controller.server.ControllerServer,
) -> None:
    # connect() は listen の後、accept の前にこの thread を起動する。元の watchdog は 2 本を accept するまで回り続けるので、
    # 別の thread で動かす
    attempt = self._listen_attempt = getattr(self, "_listen_attempt", 0) + 1
    threading.Thread(
        target=_connection_reset_watchdog, args=(self,), daemon=True
    ).start()
    while (accepted_at := _AcceptRecordingSocket.first_accepted_at) is None:
        # 待ち受けを作り直した後 (handshake が例外で終わった) なら、次の待ち受けの thread が見る
        if self._listen_attempt != attempt:
            return
        time.sleep(1)
    time.sleep(max(0.0, accepted_at + _HANDSHAKE_TIMEOUT - time.monotonic()))
    if self._listen_attempt == attempt and self.state["state"] == "connecting":
        self.state["errors"] = (
            f"the Switch connected, but the connection did not finish within {_HANDSHAKE_TIMEOUT:.0f}s"
        )
        # SIGTERM は command manager が sys.exit にするので、main thread の finally が Bluetooth の lock を戻してから終わる
        os.kill(os.getpid(), signal.SIGTERM)


nuxbt.controller.server.ControllerServer.connection_reset_watchdog = (
    _connection_reset_watchdog_with_handshake_deadline
)


# nuxbt の remove_controller は terminate だけで、controller ごとの Process と Queue を dict に残す。
# Switch に届かない間は controller を作り直すので、そのたびに command manager の fd と thread が増え、上限で止まる。
# 終わるのを待って閉じ、dict から外す。Controller は REMOVE を送った index へその後に送らない (lock の下で _index を消す) ので、
# command manager が外した index を引くことは無い。
def _remove_controller_and_close(
    self: nuxbt.nuxbt._ControllerManager, index: int
) -> None:
    process = self._children.pop(index)
    process.terminate()
    process.join(_PROCESS_EXIT_TIMEOUT)
    if process.exitcode is None:
        process.kill()
        process.join()
    # nuxbt の Bluetooth の lock (multiprocessing.Lock) は持ち主を記録しないので、signal (この SIGKILL 等) で
    # 終わった process が持っていたら誰も解放せず、次の controller が取れずに止まる。Controller は controller を同時に
    # 1 つしか作らないので、ここで lock を持ちうるのは終わったこの process だけ。空いていれば取って戻し、持たれたままなら解放する
    if not self.lock.acquire(block=False):
        logger.warning(
            "released the Bluetooth lock held by exited controller %d", index
        )
    self.lock.release()
    process.close()
    controller_queue = self._controller_queues.pop(index)
    # 読む process は終わっているので、pipe に入りきらない入力 (展開した長い macro 等) が残っていると、Queue の feeder thread
    # が書き込みで止まり、close の後も終わらず、thread・pipe の fd・入力が残る。CPython 3.13 の Queue._terminate_broken と
    # 同じ順で、先に読む側 (内部の _reader) を閉じて書き込みを EPIPE で終わらせてから閉じる。close を先にすると、feeder が
    # close の指示で読む側を閉じるのと重なって二重に閉じ、feeder が終わらない。EPIPE で終わった feeder は書く側を閉じないので閉じる
    controller_queue._reader.close()
    controller_queue.close()
    controller_queue.join_thread()
    controller_queue._writer.close()
    self.state.pop(index, None)


nuxbt.nuxbt._ControllerManager.remove_controller = _remove_controller_and_close

# controller の process は command manager の子なので、API の process からは is_alive() で見られない。signal (SIGKILL 等) で
# 終わると nuxbt は state を書き換えず、connected 等のまま残るので、pid を state に残して API から生死を見る (_process_exited)。
# また nuxbt は controller を外す直前に clear を積むので、落ちた controller を外すと、feeder がそれを書く前に読む側を閉じることが
# ある。書けなかった入力ごとに BrokenPipeError の traceback を出さないよう、EPIPE では黙って終わらせる (CPython の
# concurrent.futures が自分の Queue に使う設定。feeder の thread は最初の put で作られ、この値をそのときに読む)。
_create_controller = nuxbt.nuxbt._ControllerManager.create_controller


def _create_controller_with_pid_and_quiet_queue(
    self: nuxbt.nuxbt._ControllerManager, index: int, *args: object, **kwargs: object
) -> None:
    _create_controller(self, index, *args, **kwargs)
    self.state[index]["pid"] = self._children[index].pid
    self._controller_queues[index]._ignore_epipe = True


nuxbt.nuxbt._ControllerManager.create_controller = (
    _create_controller_with_pid_and_quiet_queue
)

# nuxbt の左スティックの変換表は、nuxbt 自身が SPI 0x603D で返す工場の較正値 (中心から右・上への幅が 1466・1583、
# 中心が 2159・1916、左・下への幅が 1517・1465) と、正負の幅が入れ替わっている。
# Switch はこの較正値で正規化するので、全倒しが上と左で届かず、右と下で範囲を超える。右スティックの表は較正値と合っている。
nuxbt.controller.input.InputParser.LEFT_STICK_CALIBRATION = {
    "center_x": 2159,
    "center_y": 1916,
    "min_x": -1517,
    "max_x": 1466,
    "min_y": -1465,
    "max_y": 1583,
}

# nuxbt は完了した macro の ID を state の finished_macros に消さずに積み、完了のたびに全件を Manager の process と往復させる。
# 長く動かすと完了ごとの処理が report の送信周期 (約 7.6 ms) を超えるので、ID を積ませない (API は macro の完了を待たない)。
# あわせて、Switch が割り当てた player 番号を state に書く。
_set_protocol_input = nuxbt.controller.input.InputParser.set_protocol_input


def _set_protocol_input_and_player(
    self: nuxbt.controller.input.InputParser,
    state: MutableMapping[str, object] | None = None,
) -> None:
    # nuxbt は state を finished_macros の更新にだけ使うので、渡さなければ ID を積まない
    _set_protocol_input(self)
    # 毎周期 (132 Hz) の IPC を避けるため、player 番号は変わったときだけ書く
    player = self.protocol.player_number
    if state is not None and player != getattr(self, "_reported_player", None):
        state["player_number"] = player
        self._reported_player = player


nuxbt.controller.input.InputParser.set_protocol_input = _set_protocol_input_and_player

# nuxbt は切断を検知すると同じ process で再接続し、切断前に積んだ入力の残りを再接続の後に続けて実行する。
# 再接続が何分後になっても古い入力を流さないよう、API は入力と入力を捨てる指示に受け付けたときの接続の番号を付け
# (_tagged)、controller の process は切断を検知したら番号を進めて解析済みの入力を捨て、
# 番号の違うものを捨てる。番号で見分けるので、切断の時点で process の間の待ち行列を移動中だったものも、届いた時期によらず捨てられる。
# API から clear_macros を送ると再接続の後に処理され、nuxbt が再接続の中で入れる入力 (待ち受けに戻って接続されたときの L+R)
# まで消えるので、controller の process の中で捨てる。
_buffer_macro = nuxbt.controller.input.InputParser.buffer_macro


def _buffer_macro_of_current_connection(
    self: nuxbt.controller.input.InputParser, macro: str, macro_id: str
) -> None:
    tag, _, body = macro.partition("\n")
    if tag != f"{_CONNECTION_TAG}{getattr(self, '_connection', 0)}":
        return
    if body == _CLEAR_INPUT:
        self.clear_macros()
        # nuxbt は待ち行列に届いた指示を周期ごとにまとめて処理するので、clear の直後に届いた入力は同じ周期で始まり、
        # 押していた入力を離した状態が送られないことがある。離した状態で待つ macro を先に積む
        _buffer_macro(self, release_macro(), macro_id)
    else:
        _buffer_macro(self, body, macro_id)


_save_connection = nuxbt.controller.server.ControllerServer.save_connection


def _save_connection_without_stale_input(
    self: nuxbt.controller.server.ControllerServer,
    error: OSError,
    state: object = None,
) -> tuple[socket.socket, socket.socket]:
    # 番号を進め、API がこれまでの番号で受け付けた入力を実行しないようにする。番号と reconnecting を 1 回で書き、
    # API が新しい番号と connected を同時に読んで、切断の後の入力を新しい番号で受け付けることが無いようにする
    self.input._connection = getattr(self.input, "_connection", 0) + 1
    self.state.update(state="reconnecting", connection=self.input._connection)
    self.input.clear_macros()
    return _save_connection(self, error, state)


nuxbt.controller.input.InputParser.buffer_macro = _buffer_macro_of_current_connection
nuxbt.controller.server.ControllerServer.save_connection = (
    _save_connection_without_stale_input
)

# ControllerServer は作成時の logger の level を保持し、DEBUG 以下 (未設定の 0 を含む) なら 132 Hz の毎周期で debug 用の
# 統計と文字列の整形をする。出力は root の INFO で捨てられるので、Nuxbt() が process を fork する前に INFO にする。
logging.getLogger("nuxbt").setLevel(logging.INFO)


class NotConnectedError(RuntimeError):
    pass


class AdapterUnavailableError(RuntimeError):
    pass


class ConnectionState(StrEnum):
    """Switch との接続の状態。

    - disconnected: controller が無い (SWITCH_ADDRESS を設定せずに起動した直後、/api/disconnect の後、作るのに失敗した後)
    - initializing: controller を作っている
    - connecting: Switch からの接続 (ペアリング・再接続) を待ち受けている。接続してきた Switch との初期化の間も含む
    - reconnecting: こちらから Switch へ接続している
    - connected: Switch に接続していて、入力を受け付ける
    - crashed: controller の process が終わった。再接続の対象があれば、RETRY_INTERVAL 秒以内に作り直す。
      無ければ /api/pair か /api/reconnect を送るまでこのまま
    """

    DISCONNECTED = "disconnected"
    INITIALIZING = "initializing"
    CONNECTING = "connecting"
    RECONNECTING = "reconnecting"
    CONNECTED = "connected"
    CRASHED = "crashed"


@dataclass(frozen=True, slots=True)
class BluetoothStatus:
    adapter_address: str | None
    switch_paired: bool | None
    switch_bonded: bool | None
    switch_connected: bool | None


@dataclass(frozen=True, slots=True)
class Status:
    state: ConnectionState
    switch_address: str | None
    error: str | None
    player: int | None
    bluetooth: BluetoothStatus | None


type _BluezObjects = dict[str, dict[str, dict[str, object]]]


def _bluez_objects() -> _BluezObjects:
    """BlueZ の D-Bus の object の path と、interface ごとの property。"""
    bus = dbus.SystemBus(private=True)
    try:
        # introspect すると、bluetoothd が応答しないときに Introspect と GetManagedObjects の 2 回分 timeout まで待つ
        manager = dbus.Interface(
            bus.get_object(SERVICE_NAME, "/", introspect=False),
            "org.freedesktop.DBus.ObjectManager",
        )
        return manager.GetManagedObjects(timeout=_BLUEZ_CALL_TIMEOUT)
    finally:
        bus.close()


def _find_device(objects: _BluezObjects, address: str) -> dict[str, object] | None:
    for interfaces in objects.values():
        device = interfaces.get(_DEVICE_INTERFACE)
        if device is not None and str(device["Address"]).upper() == address.upper():
            return device
    return None


def _is_bonded(address: str) -> bool:
    """``address`` の link key を BlueZ が保存しているか。

    :raises AdapterUnavailableError: bluetoothd に問い合わせられない
    """
    try:
        device = _find_device(_bluez_objects(), address)
    except dbus.exceptions.DBusException as e:
        raise AdapterUnavailableError(f"cannot read BlueZ devices: {e}") from e
    return device is not None and bool(device.get("Bonded", False))


def _bluetooth_status(
    adapter_path: str | None, switch_address: str | None
) -> BluetoothStatus | None:
    try:
        objects = _bluez_objects()
    except dbus.exceptions.DBusException as e:
        logger.warning("cannot read BlueZ objects: %s", e)
        return None
    adapter = (
        objects.get(adapter_path, {}).get(_ADAPTER_INTERFACE, {})
        if adapter_path is not None
        else {}
    )
    paired: bool | None = None
    bonded: bool | None = None
    connected: bool | None = None
    if switch_address is not None:
        # BlueZ は link key の無い device を切断の後に消すので、見つからなければ 3 つとも false にする
        device = _find_device(objects, switch_address) or {}
        paired = bool(device.get("Paired", False))
        bonded = bool(device.get("Bonded", False))
        connected = bool(device.get("Connected", False))
    return BluetoothStatus(
        adapter_address=str(adapter["Address"]) if "Address" in adapter else None,
        switch_paired=paired,
        switch_bonded=bonded,
        switch_connected=connected,
    )


def _process_exited(pid: int) -> bool:
    """``pid`` の process が終わっているか (Linux の /proc で見る)。

    controller の process は終わった後も、command manager が回収するまで zombie として残る。回収は次の controller を
    作るとき (Process.start) か外すとき (join) なので、Controller がその controller を使う間に pid が別の process に移ることは無い。
    """
    try:
        with open(f"/proc/{pid}/stat", "rb") as stat_file:
            stat = stat_file.read()
    except FileNotFoundError:
        return True
    # 2 つ目の field (実行ファイル名) は空白と括弧を含みうるので、最後の ')' の後の状態 (3 つ目の field) を見る
    return stat.rsplit(b")", 1)[1].split()[0] in {b"Z", b"X"}


def _connection_state(details: dict[str, Any] | None) -> ConnectionState:
    """controller の nuxbt の state の写し (``Controller._details``) から決めた接続の状態。"""
    if details is None:
        return ConnectionState.DISCONNECTED
    state = ConnectionState(details["state"])
    pid = details.get("pid")
    if (
        state is not ConnectionState.CRASHED
        and pid is not None
        and _process_exited(pid)
    ):
        return ConnectionState.CRASHED
    return state


def _tagged(details: dict[str, Any], body: str) -> str:
    """``body`` に、``details`` を読んだときの接続の番号を付けた macro。

    読んだ後に切断されると、controller の process は番号を進め、この macro を実行しない。
    """
    return f"{_CONNECTION_TAG}{details.get('connection', 0)}\n{body}"


def _notify_systemd(state: str) -> None:
    """systemd が通知の socket を渡していれば state を送る。systemd の外で動かしているときは何もしない。"""
    address = os.environ.get("NOTIFY_SOCKET")
    if not address:
        return
    if address.startswith("@"):
        address = "\0" + address[1:]
    with socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM) as sock:
        sock.sendto(state.encode(), address)


class Controller:
    """Switch 2 に 1 台の Pro Controller として接続し、接続が切れたら再接続を待つ。

    再接続の対象は、設定・``reconnect`` で渡した address か、ペアリングで接続した Switch の address。
    対象の link key を BlueZ が保存している (Bonded) ときは、こちらから一定の間隔で再接続を試す。
    保存していないとき (Switch 2 はペアリングで No Bonding を指定するので、BlueZ は保存しない) は、こちらから接続しても認証できないので、
    待ち受けを続けて本体からの再接続・再ペアリングを待つ。
    """

    def __init__(self, *, switch_address: str | None, retry_interval: float) -> None:
        # nuxbt が fork する子プロセスは、呼び出し元 (uvicorn) の Python の signal handler を引き継ぎ、
        # SIGTERM を受けても終了しなくなる。fork の間だけ既定の動作に戻し、子プロセスを SIGTERM で終わらせる。
        handlers = {
            sig: signal.signal(sig, signal.SIG_DFL)
            for sig in (signal.SIGTERM, signal.SIGINT)
        }
        try:
            # nuxbt 自身の handler は付けず、ログは root の handler (main) で出す。
            self._nx = Nuxbt(disable_logging=True)
        finally:
            for sig, handler in handlers.items():
                signal.signal(sig, handler)
        self._lock = threading.Lock()
        self._index: int | None = None
        self._switch_address = switch_address
        self._retry_interval = retry_interval
        self._next_retry = 0.0
        self._error: str | None = None
        # watcher が最後に見た controller の index と状態、その状態を見始めた時刻
        self._observed: tuple[int | None, ConnectionState] = (
            None,
            ConnectionState.DISCONNECTED,
        )
        self._observed_since = time.monotonic()
        self._stopped = threading.Event()
        self._watcher = threading.Thread(target=self._watch, daemon=True)

    def start(self) -> None:
        self._watcher.start()

    def close(self) -> None:
        self._stopped.set()
        with self._lock:
            self._detach()

    def pair(self) -> None:
        """登録済みの Switch への再接続をやめ、ペアリングを待つ。

        Switch 2 で「コントローラー」→「持ちかた/順番を変える」を開くと接続される。

        :raises AdapterUnavailableError: Bluetooth のアダプタを使えない
        """
        with self._lock:
            self._switch_address = None
            self._attach(reconnect_address=None)

    def reconnect(self, switch_address: str | None) -> None:
        """``switch_address`` (省略すると今の再接続の対象) の Switch へ接続し直す。

        link key を BlueZ が保存していない Switch には、こちらから接続せず、待ち受けを作り直す。

        :raises NotConnectedError: address を省略し、再接続の対象も無い
        :raises AdapterUnavailableError: Bluetooth のアダプタを使えない
        """
        with self._lock:
            address = switch_address or self._switch_address
            if address is None:
                raise NotConnectedError(
                    "no Switch to reconnect to: pair first or pass switch_address"
                )
            bonded = _is_bonded(address)
            self._switch_address = address
            self._attach(reconnect_address=address if bonded else None)

    def disconnect(self) -> None:
        """接続を切り、自動の再接続も止める。"""
        with self._lock:
            self._switch_address = None
            self._detach()

    def clear_input(self) -> None:
        """実行中と待ち行列の入力を捨て、押している入力を離す。Switch に接続していなければ何もしない。"""
        with self._lock:
            details = self._details()
            # 積んだ入力は切断のときに捨てている。再接続を待つ間に送ると、再接続の後に処理され、
            # nuxbt が再接続の中で入れる入力 (待ち受けに戻って接続されたときの L+R) まで消す
            if _connection_state(details) is ConnectionState.CONNECTED:
                self._nx.macro(self._index, _tagged(details, _CLEAR_INPUT), block=False)

    def status(self) -> Status:
        with self._lock:
            details = self._details()
            state = _connection_state(details)
            # player 番号は接続している間にしか書かないので、切断の後も前の接続の番号が state に残る
            player = (
                details.get("player_number")
                if state is ConnectionState.CONNECTED
                else None
            )
            adapter_path = details["adapter_path"] if details is not None else None
            switch_address = self._switch_address
            error = self._error
        # bluetoothd が応答しないと D-Bus の呼び出しは _BLUEZ_CALL_TIMEOUT まで待つので、その間 watcher と入力を止めないよう
        # lock の外で読む
        return Status(
            state=state,
            switch_address=switch_address,
            error=error,
            player=player,
            bluetooth=_bluetooth_status(adapter_path, switch_address),
        )

    def send_macro(self, macro: str) -> str:
        """macro を入力の列に積み、完了を待たずに macro の ID を返す。

        :raises NotConnectedError: Switch に接続していない
        """
        with self._lock:
            details = self._details()
            state = _connection_state(details)
            if state is not ConnectionState.CONNECTED:
                raise NotConnectedError(f"controller is {state}")
            return self._nx.macro(self._index, _tagged(details, macro), block=False)

    def _details(self) -> dict[str, Any] | None:
        """今の controller の nuxbt の state の写し。controller が無ければ None。

        状態・接続の番号・pid は、別々に読むと間に切断と再接続が挟まりうるので、1 回で読んだ写しから決める。
        """
        return self._nx.state[self._index].copy() if self._index is not None else None

    def _attach(self, *, reconnect_address: str | None) -> None:
        self._detach()
        self._next_retry = time.monotonic() + self._retry_interval
        try:
            self._index = self._nx.create_controller(
                PRO_CONTROLLER, reconnect_address=reconnect_address
            )
        except (ValueError, dbus.exceptions.DBusException) as e:
            self._error = f"bluetooth adapter unavailable: {e}"
            raise AdapterUnavailableError(self._error) from e

    def _detach(self) -> None:
        if self._index is None:
            return
        self._nx.remove_controller(self._index)
        self._index = None

    def _watch(self) -> None:
        while not self._stopped.wait(1):
            try:
                with self._lock:
                    self._tick()
            except AdapterUnavailableError:
                logger.exception("reconnect failed")
            except Exception:
                # 想定外の例外の後は nuxbt の process や共有の state が壊れていて、自動の再接続を続けられない。
                # 非 0 で終了し、systemd に API ごと起動し直させる (unit の Restart=on-failure)。
                logger.critical(
                    "controller watcher failed; exiting so that systemd restarts the API",
                    exc_info=True,
                )
                os._exit(1)
            # watcher が回っていることを systemd に伝える。lock の待ちや nuxbt の呼び出しで止まると届かなくなり、
            # unit の WatchdogSec を過ぎると systemd が API を起動し直す。
            _notify_systemd("WATCHDOG=1")

    def _tick(self) -> None:
        manager_alive = self._nx.controllers.is_alive()
        agent_alive = self._nx.agent_process.is_alive()
        nuxbt_alive = manager_alive and agent_alive
        if not nuxbt_alive:
            raise RuntimeError(
                f"a nuxbt process exited (command manager alive: {manager_alive}, agent alive: {agent_alive})"
            )
        details = self._details()
        state = _connection_state(details)
        now = time.monotonic()
        # 作り直した controller は、前の controller と同じ状態でも、作り直した後から時間を数える
        changed = (self._index, state) != self._observed
        if changed:
            self._observed = (self._index, state)
            self._observed_since = now
        if state is ConnectionState.CONNECTED:
            # 失敗の理由は、作り直した後も接続するまで残す (作り直しは失敗を見た tick の中で起きうる)
            self._error = None
            if self._switch_address is None:
                self._switch_address = details["last_connection"]
                logger.info("paired with %s", self._switch_address)
            return
        if state is ConnectionState.CRASHED:
            self._error = details["errors"] or "controller process exited"
            if changed:
                logger.error("controller %d stopped: %s", self._index, self._error)
        if (
            self._switch_address is None
            or now < self._next_retry
            or (
                state is ConnectionState.RECONNECTING
                and now - self._observed_since < _RECONNECTING_TIMEOUT
            )
        ):
            return
        # bluetoothd に問い合わせられないときも、次に試すのは retry_interval の後にする
        self._next_retry = now + self._retry_interval
        if _is_bonded(self._switch_address):
            logger.info("reconnecting to %s", self._switch_address)
            self._attach(reconnect_address=self._switch_address)
        elif state is not ConnectionState.CONNECTING:
            # link key が無い相手には、こちらから接続しても認証できないので、待ち受けを作って本体からの再接続を待つ。
            # 待ち受け (connecting) の間は、作り直すと本体からの接続を受けられない時間ができるので、そのまま続ける。
            logger.info("waiting for %s to reconnect", self._switch_address)
            self._attach(reconnect_address=None)
