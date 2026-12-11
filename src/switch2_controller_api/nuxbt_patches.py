"""nuxbt 3.3.8 の内部を差し替え、無人で動かし続けたときの不具合を避ける。import すると差し替える。

API の process が作る Nuxbt は、command manager・ペアリングを承認する agent・共有の state を持つ Manager の process を
fork し、command manager は controller ごとの process を fork して Queue で入力を渡す。差し替えが fork した process にも
引き継がれるよう、Nuxbt を作る前に import する。

差し替えた controller の process は、nuxbt の controller の state に次の key を足す。

- ``pid``: controller の process の pid
- ``connection``: 接続の番号。切断を検知するたびに 1 進む
- ``player_number``: Switch が割り当てた player 番号 (1〜4)。接続している間だけ更新する
- ``finished_input``: 最後に完了した macro の ID と、完了した時刻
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
from collections.abc import Mapping, MutableMapping
from typing import Any

import dbus
import dbus.mainloop.glib
import nuxbt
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
# Switch が HID の L2CAP を接続してきてから、2 本目の接続と handshake (Switch が player 番号と振動を設定すると終わる) の
# 期限。通常は数秒で済む
_HANDSHAKE_TIMEOUT = 60.0
# controller の process は SIGTERM で sys.exit するので通常はすぐ終わる。待っても終わらなければ SIGKILL する
_PROCESS_EXIT_TIMEOUT = 5.0
# 入力の macro の先頭に付ける、受け付けたときの接続の番号の行。controller の process が外してから nuxbt に渡す
_CONNECTION_TAG = "#connection="
# 入力を捨てる指示。nuxbt の clear_macros の命令には接続の番号を付けられないので、番号を付けた macro の本体として送る。
# macro.py が組む macro は # で始まる行を含まないので、利用者の macro がこの指示になることは無い
CLEAR_INPUT = "#clear"


def connection_number(controller_state: Mapping[str, Any]) -> int:
    """``Nuxbt.state`` の controller の state の写しが示す接続の番号。切断を検知するたびに 1 進む。"""
    return controller_state.get("connection", 0)


def finished_input(controller_state: Mapping[str, Any]) -> tuple[str, float] | None:
    """最後に完了した macro の ID と、完了した時刻 (``time.monotonic()``)。完了した macro が無ければ None。

    時刻は controller の process で読んだもので、monotonic の時計は同じ host の process の間で共通。
    """
    return controller_state.get("finished_input")


def input_for_connection(controller_state: Mapping[str, Any], macro: str) -> str:
    """``macro`` に、``controller_state`` を読んだときの接続の番号を付けた入力。

    nuxbt は切断を検知すると同じ process で再接続し、切断の前に積んだ入力の残りを再接続の後に続けて実行する。
    読んだ後に切断されると、controller の process は番号を進め、この入力を実行せずに捨てる。番号で見分けるので、
    切断の時点で process の間の Queue を移動中だった入力も、届いた時期によらず捨てられる。

    ``controller_state`` は ``Nuxbt.state`` の controller の state の写しで、呼び出し元は接続しているかの判断にも
    同じ写しを使う (別々に読むと、間に切断と再接続が挟まりうる)。``macro`` は nuxbt の macro か ``CLEAR_INPUT``。
    """
    return f"{_CONNECTION_TAG}{connection_number(controller_state)}\n{macro}"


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

# controller の process は、接続を待つ間の watchdog を daemon でない thread で動かす。remove_controller の SIGTERM で
# main thread が終わっても process がその thread を待って残り、残った process がアダプタを操作し続けるので、
# daemon thread にして SIGTERM で終わらせる。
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


# connect() は、HID の 2 本の L2CAP を順に accept して handshake を終えるまで state を connecting のままにし、
# 1 本目を accept した後の待ちに期限が無い。Controller は link key の無い相手の待ち受け (connecting) を作り直さないので、
# Switch が接続を途中で止めると回復しない。1 本目の accept から期限を置き、過ぎたら controller の process を終える
# (Controller は crashed として作り直す)。待ち受けの回数と accept した時刻は、connect() が使う socket の class を
# 差し替えて残す。
# また connect() は OSError のたびに待ち受けを作り直すので、HID の PSM を bind できない (ほかの process が使っている、
# capability が無い) と、state を connecting のまま間を置かずに繰り返す。bind の失敗は OSError でない例外にして
# controller の process を crashed で終わらせ、理由を /api/status に出す。
class _ListeningSocket(socket.socket):
    # この process で listen した回数。connect() は待ち受けを作り直すたびに listen する
    listen_count = 0
    # 今の待ち受けで最初に accept した時刻
    first_accepted_at: float | None = None

    def bind(self, address: tuple[str, int]) -> None:
        try:
            super().bind(address)
        except OSError as e:
            # connect() はアダプタの address で bind できなければ BDADDR_ANY で bind し直す。その失敗だけを変える
            if address[0] != socket.BDADDR_ANY:
                raise
            # nuxbt は 2 本を順に bind し直すので、先に bind した socket の再 bind が失敗することもある。どの PSM の
            # 失敗かはここでは決まらないので、2 本の PSM を挙げる
            raise RuntimeError(f"cannot bind the HID L2CAP PSMs 17 and 19: {e}") from e

    def listen(self, *args: int) -> None:
        super().listen(*args)
        _ListeningSocket.listen_count += 1
        _ListeningSocket.first_accepted_at = None

    def accept(self) -> tuple[socket.socket, Any]:
        connection = super().accept()
        if _ListeningSocket.first_accepted_at is None:
            _ListeningSocket.first_accepted_at = time.monotonic()
        return connection


_socket_with_listening_socket = types.ModuleType(socket.__name__)
vars(_socket_with_listening_socket).update(vars(socket))
_socket_with_listening_socket.socket = _ListeningSocket
nuxbt.controller.server.socket = _socket_with_listening_socket

_connection_reset_watchdog = (
    nuxbt.controller.server.ControllerServer.connection_reset_watchdog
)


def _connection_reset_watchdog_with_handshake_deadline(
    self: nuxbt.controller.server.ControllerServer,
) -> None:
    # connect() は 2 本の listen の後、accept の前にこの thread を起動する。元の watchdog は 2 本を accept するまで
    # 回り続けるので、別の thread で動かす
    listening = _ListeningSocket.listen_count
    threading.Thread(
        target=_connection_reset_watchdog, args=(self,), daemon=True
    ).start()
    while (accepted_at := _ListeningSocket.first_accepted_at) is None:
        # 待ち受けを作り直した後 (handshake が例外で終わった) なら、次の待ち受けの thread が見る
        if _ListeningSocket.listen_count != listening:
            return
        time.sleep(1)
    time.sleep(max(0.0, accepted_at + _HANDSHAKE_TIMEOUT - time.monotonic()))
    # 接続を終えた後に切断され、待ち受けに戻っていても、listen の前に state は connecting になるので、state の後に
    # 待ち受けの回数を見る
    if (
        self.state["state"] == "connecting"
        and _ListeningSocket.listen_count == listening
    ):
        self.state["errors"] = (
            f"the Switch connected, but the connection did not finish within {_HANDSHAKE_TIMEOUT:.0f}s"
        )
        # controller の process は command manager から SIGTERM を sys.exit にする handler を引き継ぐので、
        # main thread の finally が Bluetooth の lock を戻してから終わる
        os.kill(os.getpid(), signal.SIGTERM)


nuxbt.controller.server.ControllerServer.connection_reset_watchdog = (
    _connection_reset_watchdog_with_handshake_deadline
)


# nuxbt の remove_controller は terminate だけで、controller ごとの Process と Queue を dict に残す。
# Switch に届かない間は controller を作り直すので、そのたびに command manager の fd と thread が増え、上限で止まる。
# 終わるのを待って閉じ、dict から外す。Controller は外した index へ入力を送らないので、command manager が外した index を
# 引くことは無い。command manager が終わるとき (shutdown) も、残った controller を同じ手順で閉じる。閉じないと、終了時に
# CPython が Queue の feeder thread を待ち、command manager が終わらない。
def _close_controller(self: nuxbt.nuxbt._ControllerManager, index: int) -> None:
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
    # 読む process は終わっているので、pipe に入りきらない入力 (長い macro 等) が残っていると、Queue の feeder thread が
    # 書き込みで止まり、close の後も終わらず、thread・pipe の fd・入力が残る。CPython が読む側の壊れた Queue に使う手順で、
    # 先に読む側を閉じて書き込みを EPIPE で終わらせてから閉じる。EPIPE で終わった feeder は書く側を閉じないので閉じる
    controller_queue = self._controller_queues.pop(index)
    controller_queue._terminate_broken()
    controller_queue._writer.close()


def _remove_controller_and_close(
    self: nuxbt.nuxbt._ControllerManager, index: int
) -> None:
    _close_controller(self, index)
    self.state.pop(index, None)


def _shutdown_and_close(self: nuxbt.nuxbt._ControllerManager) -> None:
    # 共有の state は API の process が同時に閉じるので、ここでは触れない
    for index in list(self._children):
        _close_controller(self, index)
    self.controller_resources.shutdown()


nuxbt.nuxbt._ControllerManager.remove_controller = _remove_controller_and_close
nuxbt.nuxbt._ControllerManager.shutdown = _shutdown_and_close

# controller の process は command manager の子なので、API の process からは is_alive() で見られない。signal (SIGKILL 等) で
# 終わると nuxbt は state を書き換えず、connected 等のまま残るので、pid を state に残して API から生死を見る。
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
# 長く動かすと完了ごとの処理が report の送信周期 (約 7.6 ms) を超えるので、ID を積ませず、最後に完了した macro の ID と時刻
# だけを、完了ごとに 1 回書く (finished_input)。あわせて、Switch が割り当てた player 番号を state に書く。
_set_protocol_input = nuxbt.controller.input.InputParser.set_protocol_input


def _set_protocol_input_and_report_state(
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
        self._reported_player = player
    # 完了した macro の ID は、次の macro を始めるか clear_macros するまで current_macro_id に残る
    macro_id = self.current_macro_id
    finished = (
        macro_id is not None
        and not self.current_macro
        and not self.current_macro_commands
    )
    if finished and macro_id != getattr(self, "_reported_macro_id", None):
        state["finished_input"] = (macro_id, time.monotonic())
        self._reported_macro_id = macro_id


nuxbt.controller.input.InputParser.set_protocol_input = (
    _set_protocol_input_and_report_state
)

# 切断の前の入力を再接続の後に実行しないよう、controller の process は切断を検知したら接続の番号を進めて解析済みの入力を捨て、
# 番号の違う入力を捨てる (input_for_connection)。API の入力を捨てる指示 (CLEAR_INPUT) も、ここで処理する。
# nuxbt が待ち受けに戻って接続し直したときに入れる L+R は、Switch が入力を受け付けるのに要るので、CLEAR_INPUT でも捨てない。
# L+R は macro に属さない (current_macro_id が None の) まま current_macro_commands に置かれ、API の入力はどれも macro に
# 属するので、これで見分ける。
_buffer_macro = nuxbt.controller.input.InputParser.buffer_macro


def _buffer_macro_of_current_connection(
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

_save_connection = nuxbt.controller.server.ControllerServer.save_connection


def _save_connection_without_stale_input(
    self: nuxbt.controller.server.ControllerServer,
    error: OSError,
    state: object = None,
) -> tuple[socket.socket, socket.socket]:
    # 番号と reconnecting を 1 回で書き、API が新しい番号と connected を同時に読んで、切断の後の入力を新しい番号で
    # 受け付けることが無いようにする
    self.input._connection = getattr(self.input, "_connection", 0) + 1
    self.state.update(state="reconnecting", connection=self.input._connection)
    self.input.clear_macros()
    return _save_connection(self, error, state)


nuxbt.controller.server.ControllerServer.save_connection = (
    _save_connection_without_stale_input
)

# ControllerServer は作成時の logger の level を保持し、DEBUG 以下 (未設定の 0 を含む) なら 132 Hz の毎周期で debug 用の
# 統計と文字列の整形をする。出力は root の INFO で捨てられるので、Nuxbt() が process を fork する前に INFO にする。
logging.getLogger("nuxbt").setLevel(logging.INFO)
