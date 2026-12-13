"""
nuxbt 3.3.8 の内部を差し替え、無人で動かし続けたときの不具合を避ける。import すると差し替える。

nuxbt は次の process で動く。

- API の process: Controller がこの module の ``Nuxbt`` を作る
- ペアリングを承認する agent: ``Nuxbt`` が fork する
- command manager: ``Nuxbt`` が fork し、controller ごとの process を fork して Queue で入力を渡す
- controller の process: Switch と Bluetooth で話す
- Manager: ``Nuxbt`` と command manager がそれぞれ起動し、controller の state を process の間で共有する

controller の process は、nuxbt の controller の state に次の key を足し、API の process がそれを読む。

- ``pid``: controller の process の pid (command manager が書く)
- ``connection``: 接続の番号。切断を検知するたびに 1 進む
- ``player_number``: Switch が割り当てた player 番号 (1〜4)。接続している間だけ更新する
- ``finished_input``: 最後に完了した macro の ID と、完了した時刻
- ``first_connection``: 待ち受けで最初に接続を受けた Switch の address

また、nuxbt が最初の接続でしか書かない ``last_connection`` (接続した Switch の address) を、待ち受けに戻った後の接続でも書く。

ty は module の関数と class を別の値で置き換える代入を型の不一致とするので、その代入では ty の ``invalid-assignment`` を抑制する。
"""

import atexit
import errno
import functools
import logging
import multiprocessing
import os
import signal
import socket
import sys
import threading
import time
import traceback
import types
from collections.abc import Mapping, MutableMapping
from pathlib import Path
from typing import Any, cast, override

import dbus
import dbus.mainloop.glib
import nuxbt
import nuxbt.bluez
import nuxbt.controller.input
import nuxbt.controller.server
import nuxbt.nuxbt
from gi.repository import GLib
from nuxbt.agent import (
    AGENT_MANAGER_INTERFACE,
    BLUEZ_OBJECT_PATH,
    SERVICE_NAME,
    BlueZAgent,
)

from switch2_controller_api.macro import release_macro

logger = logging.getLogger(__name__)

# 以下の差し替えは nuxbt 3.3.8 の内部の作りに依存する。版を上げるときは、差し替えが今も効くかを確かめてからこの値を変える
_PATCHED_NUXBT_VERSION = "3.3.8"
if nuxbt.__version__ != _PATCHED_NUXBT_VERSION:
    raise RuntimeError(
        f"this API patches nuxbt {_PATCHED_NUXBT_VERSION} internals, but nuxbt {nuxbt.__version__} is installed"
    )

_AGENT_PATH = "/org/bluez/nuxbt_agent"
# Switch が HID の L2CAP の 2 本をつないでから、handshake (Switch が player 番号と振動を設定すると終わる) を終えるまでの
# 期限。通常は数秒で済む
_HANDSHAKE_TIMEOUT = 60.0
# controller の process は SIGTERM で sys.exit するので通常はすぐ終わる。待っても終わらなければ SIGKILL する
_PROCESS_EXIT_TIMEOUT = 5.0
# 入力の macro の先頭に付ける、受け付けたときの接続の番号の行。controller の process が外してから nuxbt に渡す
_CONNECTION_TAG = "#connection="
# 入力を捨てる指示。nuxbt の clear_macros の命令には接続の番号を付けられないので、番号を付けた macro の本体として送る。
# macro.py が組む macro は # で始まる行を含まないので、利用者の macro がこの指示になることは無い
CLEAR_INPUT = "#clear"


def _describe_exception(exception: BaseException | None) -> str:
    """
    ``exception`` と、その原因の例外 (``raise ... from``) を ``型: message`` で表し、後に起きたものから順に `` <- `` で
    つないだ 1 行。
    """
    descriptions = []
    seen: set[int] = set()
    current = exception
    # 原因の連鎖は循環しうる (raise e from e) ので、一度見た例外に戻ったら止める
    while current is not None and id(current) not in seen:
        seen.add(id(current))
        message = str(current)
        name = type(current).__name__
        descriptions.append(f"{name}: {message}" if message else name)
        current = current.__cause__
    return " <- ".join(descriptions)


def connection_number(controller_state: Mapping[str, Any]) -> int:
    """``Nuxbt.state`` の controller の state の写しが示す接続の番号。切断を検知するたびに 1 進む。"""
    return cast("int", controller_state.get("connection", 0))


def finished_input(controller_state: Mapping[str, Any]) -> tuple[str, float] | None:
    """
    最後に完了した macro の ID と、完了した時刻 (``time.monotonic()``)。完了した macro が無ければ None。

    時刻は controller の process で読んだもので、monotonic の時計は同じ host の process の間で共通。
    """
    return cast("tuple[str, float] | None", controller_state.get("finished_input"))


def process_exited(controller_state: Mapping[str, Any]) -> bool:
    """
    ``Nuxbt.state`` の controller の state の写しが示す controller の process が終わっているか (Linux の /proc で見る)。

    process を作る前 (pid が無い) は False。controller の process は終わった後も、command manager が回収するまで zombie として
    残る。回収は次の controller を作るとき (Process.start) か外すとき (join) なので、Controller がその controller を使う間に
    pid が別の process に移ることは無い。
    """
    pid = controller_state.get("pid")
    if pid is None:
        return False
    try:
        stat = Path(f"/proc/{pid}/stat").read_bytes()
    except FileNotFoundError:
        return True
    # 2 つ目の field (実行ファイル名) は空白と括弧を含みうるので、最後の ')' の後の状態 (3 つ目の field) を見る
    return stat.rsplit(b")", 1)[1].split()[0] in {b"Z", b"X"}


def input_for_connection(controller_state: Mapping[str, Any], *, macro: str) -> str:
    """
    ``macro`` に、``controller_state`` を読んだときの接続の番号を付けた入力。

    nuxbt は切断を検知すると同じ process で再接続し、切断の前に積んだ入力の残りを再接続の後に続けて実行する。
    読んだ後に切断されると、controller の process は番号を進め、この入力を実行せずに捨てる。番号で見分けるので、
    切断の時点で process の間の Queue を移動中だった入力も、届いた時期によらず捨てられる。

    ``controller_state`` は ``Nuxbt.state`` の controller の state の写しで、呼び出し元は接続しているかの判断にも
    同じ写しを使う (別々に読むと、間に切断と再接続が挟まりうる)。``macro`` は nuxbt の macro か ``CLEAR_INPUT``。
    """
    return f"{_CONNECTION_TAG}{connection_number(controller_state)}\n{macro}"


class Nuxbt(nuxbt.nuxbt.Nuxbt):
    """
    この API が使う nuxbt の Nuxbt。controller の作り方を直し、agent の登録を待つ method と常駐の process の生死を読む
    method を足す。
    """

    @override
    def create_controller(  # ty: ignore[incompatible-method-override] - アダプタを呼び出し元が決めるよう、引数を変える
        self,
        controller_type: nuxbt.nuxbt.ControllerTypes,
        *,
        adapter_path: str,
        reconnect_address: str | None = None,
    ) -> int:
        """
        ``adapter_path`` のアダプタで controller を作り、作り始め (initializing) を抜けるのを待って index を返す。

        アダプタは呼び出し元が決める。nuxbt は D-Bus の既定の timeout (25 s) で待ってアダプタを探し、使っていないアダプタの
        set の先頭を使うので、process ごとに選ぶアダプタが変わりうる。

        :raises RuntimeError: controller が initializing を抜ける前に command manager が終わった
        :raises OSError | EOFError: controller の state を共有する Manager が終わった (command manager が終わると、
            controller の state を持つ Manager も終わる)
        """
        with self._controller_lock:
            index = self._controller_counter
            self._controller_counter += 1
            self._adapters_in_use[adapter_path] = index
            self._controller_adapter_lookup[index] = adapter_path
            self.task_queue.put(
                {
                    "command": nuxbt.nuxbt.NuxbtCommands.CREATE_CONTROLLER,
                    "arguments": {
                        "controller_index": index,
                        "controller_type": controller_type,
                        "adapter_path": adapter_path,
                        "colour_body": None,
                        "colour_buttons": None,
                        "reconnect_address": reconnect_address,
                    },
                }
            )
            # nuxbt は state が connecting・reconnecting・crashed のどれかになるまで待つ。reconnect_address を渡した controller は
            # handshake を待たずに reconnecting から connected へ移るので、その間 (数十 ms) を見逃すと待ち続ける。initializing を
            # 抜けたら戻る。nuxbt は例外で終わると crashed と理由 (errors) を別々に書くので、crashed は理由を書くまで待つ。
            # signal で終わった controller の process は state を書き換えないので、process の終了でも戻る
            while True:
                if not self.controllers.is_alive():
                    raise RuntimeError(
                        f"the nuxbt command manager exited while creating controller {index}"
                    )
                if index in self.manager_state:
                    controller_state = self.manager_state[index].copy()
                    state = controller_state["state"]
                    failure_reported = state == "crashed" and controller_state["errors"]
                    if (
                        state not in {"initializing", "crashed"}
                        or failure_reported
                        or process_exited(controller_state)
                    ):
                        return index
                time.sleep(1 / 30)

    @override
    def remove_controller(self, controller_index: int) -> None:
        """
        controller を外し、その process が終わるまで待つ。

        command manager は controller の process を終わらせてから (終わらなければ SIGKILL してから) 共有の state から外すので、
        外れるまで待つ。command manager が終わったら待たない。

        :raises ValueError: ``controller_index`` の controller が無い
        :raises OSError | EOFError: controller の state を共有する Manager が終わった
        """
        super().remove_controller(controller_index)
        while controller_index in self.manager_state and self.controllers.is_alive():
            time.sleep(1 / 30)

    def wait_for_agent(self) -> None:
        """
        ペアリングを承認する agent が BlueZ への登録を終えるまで待つ。

        :raises RuntimeError: 登録を終える前に agent の process が終わった (bluetoothd が応答しない等)
        """
        # Nuxbt() は agent の process を起動するだけで、登録を待たない。bluetoothd が応答しないと、agent は introspection と
        # 登録の呼び出しの D-Bus の既定の timeout (25 s ずつ) の後に終わる
        while not _agent_registered.wait(0.1):
            if not self.agent_process.is_alive():
                raise RuntimeError(
                    "the nuxbt agent exited before it registered with BlueZ"
                )

    def exited_processes(self) -> list[str]:
        """終わった常駐の process (command manager・agent・共有の state を持つ Manager) の名前。"""
        exited = [
            name
            for name, process in (
                ("command manager", self.controllers),
                ("agent", self.agent_process),
            )
            if not process.is_alive()
        ]
        # Manager の process の生死を見る公開の method は無く、controller が無い間は共有の state を読まないので、要求を送って
        # 確かめる。終わっていれば失敗する。応答しなければ止まり、watcher が systemd の watchdog に知らせなくなる
        try:
            len(self.manager_state)
        except (OSError, EOFError):
            exited.append("state manager")
        return exited


# agent の process が BlueZ への登録を終えたこと。Nuxbt() が agent の process を fork するより前に作り、その process が set する
_agent_registered = multiprocessing.Event()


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
    _agent_registered.set()
    GLib.MainLoop().run()


nuxbt.nuxbt.run_agent_loop = _run_agent_loop  # ty: ignore[invalid-assignment]


# nuxbt の _ControllerManager は、command manager で ControllerServer を作ってから controller の process を fork する。
# ControllerServer は BlueZ の D-Bus の接続と introspection を求める proxy を作るので、main loop の無い command manager に、
# 保留中の呼び出しと接続が controller ごとに残り、fork した controller の process は前の controller が読み残した応答を
# 引き継ぐ。ControllerServer は controller の process の中で作り、command manager は D-Bus に触れない。
class _ControllerProcess:
    """command manager で ControllerServer の代わりに作り、controller の process で _ControllerServer を作って動かす。"""

    # nuxbt の run() が例外で終わったときの例外。controller の process ごとに 1 つ (_describe_current_exception が残す)
    failure: BaseException | None = None

    def __init__(
        self,
        controller_type: nuxbt.nuxbt.ControllerTypes,
        *,
        state: MutableMapping[str, object],
        **kwargs: object,
    ) -> None:
        self._controller_type = controller_type
        self._state = state
        self._kwargs = kwargs

    def run(self, reconnect_address: str | None = None) -> None:
        try:
            server = _ControllerServer(
                self._controller_type, state=self._state, **self._kwargs
            )
        except Exception as e:
            # API が理由の無い crashed を読まないよう、理由と同時に書く
            self._state.update(state="crashed", errors=_describe_exception(e))
            logger.exception("cannot create the controller")
            return
        server.run(reconnect_address)
        # nuxbt は例外で終わると、state の crashed と理由を別々に書く。traceback は理由を書いた後に出し、その間を延ばさない
        if _ControllerProcess.failure is not None:
            logger.error(
                "controller process failed", exc_info=_ControllerProcess.failure
            )


nuxbt.nuxbt.ControllerServer = _ControllerProcess  # ty: ignore[invalid-assignment]


# nuxbt の remove_controller は terminate だけで、controller ごとの Process と Queue を dict に残す。
# Switch に届かない間は controller を作り直すので、そのたびに command manager の fd と thread が増え、上限で止まる。
# 終わるのを待って閉じ、dict から外す。Controller は外した index へ入力を送らないので、command manager が外した index を
# 引くことは無い。command manager が終わるとき (shutdown) も、残った controller を同じ手順で閉じる。閉じないと、終了時に
# CPython が Queue の feeder thread を待ち、command manager が終わらない。
def _close_controller(self: nuxbt.nuxbt._ControllerManager, *, index: int) -> None:
    # 作る途中で失敗した controller には process が無い (_create_controller_with_pid_and_quiet_queue)
    process = self._children.pop(index, None)
    if process is not None:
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
    # 読む process は終わっているので、pipe に入りきらない入力 (長い macro 等) が残っていると、Queue の feeder thread が
    # 書き込みで止まり、close の後も終わらず、thread・pipe の fd・入力が残る。CPython が読む側の壊れた Queue に使う手順で、
    # 先に読む側を閉じて書き込みを EPIPE で終わらせてから閉じる。EPIPE で終わった feeder は書く側を閉じないので閉じる
    controller_queue = self._controller_queues.pop(index)
    controller_queue._terminate_broken()
    controller_queue._writer.close()


def _remove_controller_and_close(  # noqa: PLR0917 - nuxbt が位置引数で呼ぶ method の差し替え
    self: nuxbt.nuxbt._ControllerManager, index: int
) -> None:
    _close_controller(self, index=index)
    self.state.pop(index, None)


def _shutdown_and_close(self: nuxbt.nuxbt._ControllerManager) -> None:
    # 共有の state は API の process が同時に閉じるので、ここでは触れない
    for index in list(self._controller_queues):
        _close_controller(self, index=index)
    self.controller_resources.shutdown()


nuxbt.nuxbt._ControllerManager.remove_controller = _remove_controller_and_close
nuxbt.nuxbt._ControllerManager.shutdown = _shutdown_and_close

# command manager の process で controller を作る。
# - 作る途中の例外 (fork の失敗、fd の不足) では、nuxbt のとおり command manager を終わらせる。API は command manager が
#   終わったのを見て終わり、systemd が起動し直す。捕まえて続けると、fork の失敗のたびに CPython (3.13) が作った pipe を 4 本
#   閉じずに残し、fd の上限に達した後は作成がすべて失敗したまま戻らない。起動していない process は、終わるときの shutdown が
#   terminate できないので外してから終わる。
# - controller の process は command manager の子なので、API の process からは is_alive() で見られない。signal (SIGKILL 等) で
#   終わると nuxbt は state を書き換えず、connected 等のまま残るので、pid を state に残して API から生死を見る。
# - nuxbt は controller を外す直前に clear を積むので、落ちた controller を外すと、feeder がそれを書く前に読む側を閉じることが
#   ある。書けなかった入力ごとに BrokenPipeError の traceback を出さないよう、EPIPE では黙って終わらせる (CPython の
#   concurrent.futures が自分の Queue に使う設定。feeder の thread は最初の put で作られ、この値をそのときに読む)。
_create_controller = nuxbt.nuxbt._ControllerManager.create_controller


def _create_controller_with_pid_and_quiet_queue(  # noqa: PLR0917 - nuxbt が位置引数で呼ぶ method の差し替え
    self: nuxbt.nuxbt._ControllerManager, index: int, *args: object, **kwargs: object
) -> None:
    try:
        _create_controller(self, index, *args, **kwargs)
    except BaseException:
        # nuxbt の command manager は、終わるときに例外を sys.exit(0) で置き換えるので、理由はここで残す
        logger.exception(
            "cannot create controller %d; ending the command manager", index
        )
        self._children.pop(index, None)
        raise
    self.state[index]["pid"] = self._children[index].pid
    self._controller_queues[index]._ignore_epipe = True


nuxbt.nuxbt._ControllerManager.create_controller = (
    _create_controller_with_pid_and_quiet_queue
)


# controller の process は、接続を待つ間の watchdog を daemon でない thread で動かす。remove_controller の SIGTERM で
# main thread が終わっても process がその thread を待って残り、残った process がアダプタを操作し続けるので、
# daemon thread にして SIGTERM で終わらせる。
nuxbt.controller.server.Thread = functools.partial(threading.Thread, daemon=True)  # ty: ignore[invalid-assignment]


# nuxbt の find_objects と BlueZ.remove_device は、introspection を求める proxy を作り、その method を呼ばずに path だけを
# 使う。controller の process には D-Bus の message を処理する main loop が無いので、読まれない introspection の応答は接続の
# 受信の列に残り続ける。待ち受けの間は nuxbt の watchdog (connection_reset_watchdog) が 0.1 s ごとに device を探し、接続と
# 切断を 2 回繰り返した device を消すので、memory が増え続け、同じ接続での D-Bus の呼び出しも遅くなる。proxy を作らずに呼ぶ。
def _find_object_paths(  # noqa: PLR0917 - nuxbt が位置引数で呼ぶ関数の差し替え
    bus: dbus.Bus, service_name: str, interface_name: str
) -> list[str]:
    objects = bus.call_blocking(
        service_name,
        "/",
        "org.freedesktop.DBus.ObjectManager",
        "GetManagedObjects",
        "",
        (),
    )
    return [
        str(path)
        for path, interfaces in objects.items()
        if interface_name in interfaces
    ]


nuxbt.bluez.find_objects = _find_object_paths  # ty: ignore[invalid-assignment]


def _remove_device_by_path(self: nuxbt.bluez.BlueZ, path: str) -> None:  # noqa: PLR0917 - nuxbt が位置引数で呼ぶ method の差し替え
    self.adapter.RemoveDevice(dbus.ObjectPath(path))


nuxbt.bluez.BlueZ.remove_device = _remove_device_by_path


# controller の process は、例外で終わると traceback.format_exc() の全文を state の errors に書き、API はそれを
# /api/status の error として返す。errors には例外の型と message (原因の例外を含む) を書き、traceback は
# _ControllerProcess が journal に出す。
def _describe_current_exception() -> str:
    _ControllerProcess.failure = sys.exception()
    return _describe_exception(_ControllerProcess.failure)


_traceback_with_summary = types.ModuleType(traceback.__name__)
vars(_traceback_with_summary).update(
    vars(traceback), format_exc=_describe_current_exception
)
nuxbt.controller.server.traceback = _traceback_with_summary  # ty: ignore[invalid-assignment]


# connect() と reconnect() が使う socket の class。handshake の期限 (_ControllerServer.connection_reset_watchdog) のために、
# 待ち受けの回数と、待ち受けで最初に accept した時刻を残す。
# また connect() は OSError のたびに待ち受けを作り直すので、Bluetooth の socket を作れない (kernel が Bluetooth に
# 対応していない、ネットワーク名前空間を分けたコンテナ) か、HID の PSM を bind できない (ほかの process が使っている、
# capability が無い) と、state を connecting のまま間を置かずに繰り返す。どちらも OSError でない例外にして
# controller の process を crashed で終わらせ、理由を /api/status に出す。
class _HidSocket(socket.socket):
    # この process で listen した回数。connect() は待ち受けを作り直すたびに listen する
    listen_count = 0
    # 今の待ち受けで最初に accept した時刻
    first_accepted_at: float | None = None

    def __init__(self, *args: int, **kwargs: int) -> None:
        try:
            super().__init__(*args, **kwargs)
        except OSError as e:
            raise RuntimeError("cannot create a Bluetooth socket") from e

    @override
    def bind(self, address: tuple[str, int]) -> None:  # ty: ignore[incompatible-method-override] - nuxbt は (address, PSM) だけを渡す
        try:
            super().bind(address)
        except OSError as e:
            # connect() はアダプタの address で bind できなければ BDADDR_ANY で bind し直す。その失敗だけを変える
            if address[0] != socket.BDADDR_ANY:
                raise
            # nuxbt は 2 本を順に bind し直すので、先に bind できた socket の再 bind が EBADFD で失敗することもある。
            # そのときは、bind し直す前の失敗 (もう 1 本の PSM が使われている等) を原因にする。どの PSM の失敗かは
            # ここでは決まらないので、2 本の PSM を挙げる
            cause = e.__context__ if e.errno == errno.EBADFD and e.__context__ else e
            raise RuntimeError("cannot bind the HID L2CAP PSMs 17 and 19") from cause

    @override
    def listen(self, *args: int) -> None:
        super().listen(*args)
        _HidSocket.listen_count += 1
        _HidSocket.first_accepted_at = None

    @override
    def accept(self) -> tuple[socket.socket, Any]:
        connection = super().accept()
        if _HidSocket.first_accepted_at is None:
            _HidSocket.first_accepted_at = time.monotonic()
        return connection


_socket_with_hid_socket = types.ModuleType(socket.__name__)
vars(_socket_with_hid_socket).update(vars(socket), socket=_HidSocket)
nuxbt.controller.server.socket = _socket_with_hid_socket  # ty: ignore[invalid-assignment]


class _ControllerServer(nuxbt.controller.server.ControllerServer):
    """controller の process で動かす nuxbt の ControllerServer。_ControllerProcess が作る。"""

    def __init__(self, *args: object, **kwargs: object) -> None:
        # ControllerServer は、終了時に raw の HCI Reset を送る _on_exit を atexit に登録する。controller を外すたびに、
        # kernel と bluetoothd の知らない Reset がアダプタに届くので、作り終えたときも作る途中で失敗したときも登録を外す
        try:
            super().__init__(*args, **kwargs)
        finally:
            atexit.unregister(self._on_exit)

    # connect() は、HID の 2 本の L2CAP を interrupt channel・control channel の順に accept して handshake を終えるまで
    # state を connecting のままにし、accept した後の待ちに期限が無い。Controller は link key の無い相手の待ち受け
    # (connecting) を作り直さないので、Switch が接続を途中で止めると回復しない。1 本目の accept から期限を置き、過ぎたら
    # controller の process を終える (Controller は crashed として作り直す)。HID では Switch が control channel を先に
    # つなぐので、1 本目を accept した時点で 2 本ともつながっており、期限がかかるのは handshake の間になる。control channel
    # だけをつないで止まった場合は accept が返らないので、期限はかからない。
    @override
    def connection_reset_watchdog(self) -> None:
        # connect() は 2 本の listen の後、accept の前にこの thread を起動する。元の watchdog は 2 本を accept するまで
        # 回り続けるので、別の thread で動かす
        listening = _HidSocket.listen_count
        connection = getattr(self.input, "_connection", 0)
        threading.Thread(target=super().connection_reset_watchdog, daemon=True).start()
        while (accepted_at := _HidSocket.first_accepted_at) is None:
            # 待ち受けを作り直した後 (handshake が例外で終わった) なら、次の待ち受けの thread が見る
            if _HidSocket.listen_count != listening:
                return
            time.sleep(1)
        time.sleep(max(0.0, accepted_at + _HANDSHAKE_TIMEOUT - time.monotonic()))
        # 待ち受けを作り直したか (listen の回数が進む)、接続を終えた後に切断された (connecting を書く前に接続の番号が進む)
        # なら、次の待ち受けの thread が見る
        if (
            self.state["state"] == "connecting"
            and _HidSocket.listen_count == listening
            and getattr(self.input, "_connection", 0) == connection
        ):
            self.state["errors"] = (
                f"the Switch connected, but the connection did not finish within {_HANDSHAKE_TIMEOUT:.0f}s"
            )
            # controller の process は command manager から SIGTERM を sys.exit にする handler を引き継ぐので、
            # main thread の finally が Bluetooth の lock を戻してから終わる
            os.kill(os.getpid(), signal.SIGTERM)

    # 切断の前の入力を再接続の後に実行しないよう、切断を検知したら接続の番号を進めて解析済みの入力を捨て、番号の違う入力を
    # 捨てる (input_for_connection)。
    @override
    def save_connection(
        self, error: OSError, state: object = None
    ) -> tuple[socket.socket, socket.socket]:
        # 番号と reconnecting を 1 回で書き、API が新しい番号と connected を同時に読んで、切断の後の入力を新しい番号で
        # 受け付けることが無いようにする
        # 接続の番号は、nuxbt の InputParser にこの API が足す属性
        self.input._connection = getattr(self.input, "_connection", 0) + 1  # ty: ignore[missing-attribute]
        # nuxbt の state の型は、接続の番号を含まない初期値から推論される
        self.state.update(state="reconnecting", connection=self.input._connection)  # ty: ignore[invalid-argument-type, missing-attribute]
        self.input.clear_macros()
        return cast(
            "tuple[socket.socket, socket.socket]",
            super().save_connection(error, state),
        )

    # save_connection は、再接続できずに待ち受け (connect) へ移った後、前と別の Switch の接続も受ける。nuxbt は最初の接続
    # でしか接続先を state に書かず、この経路では connected を書いてから接続先を決めるので、API が対象と別の Switch を
    # 見分けられるよう、待ち受けで接続を受けたら connected より先に書く (API が connected と前の接続先を同時に読まない
    # ように)。最初に接続を受けた Switch も別に残す。API が state を読む前に、その Switch の切断と別の Switch の接続が
    # 続いても、ペアリングで再接続の対象にする Switch が替わらないようにするため
    @override
    def connect(self) -> tuple[socket.socket, socket.socket]:
        interrupt_channel, control_channel = cast(
            "tuple[socket.socket, socket.socket]", super().connect()
        )
        peer = interrupt_channel.getpeername()[0]
        self.state.setdefault("first_connection", peer)
        self.state["last_connection"] = peer
        return interrupt_channel, control_channel


# nuxbt は上の override を self から名前で呼ぶので、版を上げて名前が変わると、override が呼ばれないまま動く。import の時点で
# base に同じ名前があることを確かめ、無ければ AttributeError で止める
for _overridden in ("connection_reset_watchdog", "save_connection", "connect"):
    getattr(nuxbt.controller.server.ControllerServer, _overridden)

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
# 長く動かすと完了ごとの処理が nuxbt の入力を進める周期 (約 7.6 ms) を超えるので、ID を積ませず、最後に完了した macro の ID と時刻
# だけを、完了ごとに 1 回書く (finished_input)。あわせて、Switch が割り当てた player 番号を state に書く。
_set_protocol_input = nuxbt.controller.input.InputParser.set_protocol_input


def _set_protocol_input_and_report_state(  # noqa: PLR0917 - nuxbt が位置引数で呼ぶ method の差し替え
    self: nuxbt.controller.input.InputParser,
    state: MutableMapping[str, object] | None = None,
) -> None:
    # nuxbt は macro の最後の行を実行している間に次の macro を読み込み、current_macro_id を次の macro に移すので、
    # 前の macro の完了が見えない。行を実行している間は次の macro を見せず、最後の行を終えた次の周期に読み込ませる
    macro_buffer = self.macro_buffer
    running_step = self.current_macro_commands is not None
    if running_step:
        self.macro_buffer = []
    try:
        # nuxbt は state を finished_macros の更新にだけ使うので、渡さなければ ID を積まない
        _set_protocol_input(self)
    finally:
        if running_step:
            self.macro_buffer = macro_buffer
    if state is None:
        return
    # 毎周期 (132 Hz) の IPC を避けるため、どちらも変わったときだけ書く
    player = self.protocol.player_number
    if player != getattr(self, "_reported_player", None):
        state["player_number"] = player
        self._reported_player = player  # ty: ignore[missing-attribute] - nuxbt の InputParser にこの API が足す属性
    # 完了した macro の ID は、次の macro を始めるか clear_macros するまで current_macro_id に残る
    macro_id = self.current_macro_id
    finished = (
        macro_id is not None
        and not self.current_macro
        and not self.current_macro_commands
    )
    if finished and macro_id != getattr(self, "_reported_macro_id", None):
        state["finished_input"] = (macro_id, time.monotonic())
        self._reported_macro_id = macro_id  # ty: ignore[missing-attribute] - nuxbt の InputParser にこの API が足す属性


nuxbt.controller.input.InputParser.set_protocol_input = (
    _set_protocol_input_and_report_state
)

# 番号の違う入力 (input_for_connection) は捨てる。API の入力を捨てる指示 (CLEAR_INPUT) も、ここで処理する。
# nuxbt が待ち受けに戻って接続し直したときに入れる L+R は、Switch が入力を受け付けるのに要るので、CLEAR_INPUT でも捨てない。
# L+R は macro に属さない (current_macro_id が None の) まま current_macro_commands に置かれ、API の入力はどれも macro に
# 属するので、これで見分ける。
_buffer_macro = nuxbt.controller.input.InputParser.buffer_macro


def _buffer_macro_of_current_connection(  # noqa: PLR0917 - nuxbt が位置引数で呼ぶ method の差し替え
    self: nuxbt.controller.input.InputParser, macro: str, macro_id: str
) -> None:
    tag, _, body = macro.partition("\n")
    if tag != f"{_CONNECTION_TAG}{getattr(self, '_connection', 0)}":
        return
    if body == CLEAR_INPUT:
        reconnect_input = (
            self.current_macro_commands if self.current_macro_id is None else None
        )
        self.clear_macros()
        self.current_macro_commands = reconnect_input
        # nuxbt は Queue に届いた指示を周期ごとにまとめて処理するので、clear の直後に届いた入力は同じ周期で始まり、
        # 押していた入力を離した状態が送られないことがある。離した状態で待つ macro を先に積む
        _buffer_macro(self, release_macro().text, macro_id)
    else:
        _buffer_macro(self, body, macro_id)


nuxbt.controller.input.InputParser.buffer_macro = _buffer_macro_of_current_connection

# ControllerServer は作成時の logger の level を保持し、DEBUG 以下 (未設定の 0 を含む) なら 132 Hz の毎周期で debug 用の
# 統計と文字列の整形をする。出力は root の INFO で捨てられるので、Nuxbt() が process を fork する前に INFO にする。
logging.getLogger("nuxbt").setLevel(logging.INFO)
