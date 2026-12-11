"""nuxbt で Pro Controller を模し、Switch 2 との接続と入力を受け持つ。

nuxbt の API は multiprocessing の Manager の proxy を共有するので、呼び出しは 1 つの lock で直列化する。
"""

import logging
import math
import os
import signal
import socket
import threading
import time
from collections import deque
from dataclasses import dataclass
from enum import StrEnum
from typing import Any, NamedTuple

import dbus.exceptions
from nuxbt import PRO_CONTROLLER, Nuxbt

from switch2_controller_api.bluez import BluetoothStatus, bluetooth_status, is_bonded
from switch2_controller_api.errors import (
    AdapterUnavailableError,
    InputBacklogError,
    NotConnectedError,
)
from switch2_controller_api.macro import CYCLES_PER_SECOND, Macro, release_macro
from switch2_controller_api.nuxbt_patches import (
    CLEAR_INPUT,
    connection_number,
    finished_input,
    input_for_connection,
)

logger = logging.getLogger(__name__)

# nuxbt の reconnect() は PSM 17 と 19 へ順に L2CAP で接続し、kernel は応答の無い L2CAP の接続を 40 秒で打ち切る
# (L2CAP_CONN_TIMEOUT)。接続した後の handshake の待ちには期限が無い。reconnect() 1 回分 (2 本分) より長く reconnecting が
# 続いたら、止まったものとして controller を作り直す。切断の後の nuxbt は reconnect() を 2 回試すので、2 回目の途中で
# 作り直すことがあるが、作り直した controller が再接続か待ち受けを続ける
_RECONNECTING_TIMEOUT = 90.0
# 実行を待つ入力がこの秒数分を超えている間は、新しい入力を受け付けない。nuxbt は受け取った入力を上限なく溜めるので、
# 実行より速く送り続けると、入力が遅れ続け、controller の process の memory が増え続ける。1 つの入力はこの秒数より長くてよい
MAX_PENDING_INPUT_SECONDS = 60.0


class _PendingInput(NamedTuple):
    macro_id: str
    cycles: int
    sent_at: float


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
class Status:
    state: ConnectionState
    switch_address: str | None
    error: str | None
    player: int | None
    pending_input_seconds: float
    bluetooth: BluetoothStatus | None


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
        # 送った順の、完了を確かめていない入力と、それを送った接続 (controller の index と接続の番号)。
        # controller の process は、切断と作り直しで積んだ入力を捨てる
        self._pending_inputs: deque[_PendingInput] = deque()
        self._pending_connection: tuple[int, int] | None = None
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
            bonded = is_bonded(address)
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
                macro_id = self._nx.macro(
                    self._index, input_for_connection(details, CLEAR_INPUT), block=False
                )
                # controller の process は、捨てた入力の代わりに入力を離す macro を clear と同じ ID で積む
                self._pending_inputs.clear()
                self._pending_inputs.append(
                    _PendingInput(macro_id, release_macro().cycles, time.monotonic())
                )
                self._pending_connection = (self._index, connection_number(details))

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
            # 切断と controller の作り直しで、controller の process は積んだ入力を捨てる
            pending_input_seconds = (
                self._settle_pending_inputs(details, time.monotonic())
                / CYCLES_PER_SECOND
                if state is ConnectionState.CONNECTED
                else 0.0
            )
            adapter_path = details["adapter_path"] if details is not None else None
            switch_address = self._switch_address
            error = self._error
        # bluetoothd が応答しないと D-Bus の呼び出しは数秒待つので、その間 watcher と入力を止めないよう
        # lock の外で読む
        return Status(
            state=state,
            switch_address=switch_address,
            error=error,
            player=player,
            pending_input_seconds=pending_input_seconds,
            bluetooth=bluetooth_status(adapter_path, switch_address),
        )

    def send_macro(self, macro: Macro) -> str:
        """macro を入力の列に積み、完了を待たずに macro の ID を返す。

        :raises NotConnectedError: Switch に接続していない
        :raises InputBacklogError: 実行を待つ入力が多すぎる
        """
        with self._lock:
            details = self._details()
            state = _connection_state(details)
            if state is not ConnectionState.CONNECTED:
                raise NotConnectedError(f"controller is {state}")
            now = time.monotonic()
            pending = self._settle_pending_inputs(details, now)
            if pending > MAX_PENDING_INPUT_SECONDS * CYCLES_PER_SECOND:
                pending_seconds = pending / CYCLES_PER_SECOND
                raise InputBacklogError(
                    f"{pending_seconds:.0f}s of input is waiting; wait or send /api/clear",
                    retry_after=pending_seconds - MAX_PENDING_INPUT_SECONDS,
                )
            macro_id = self._nx.macro(
                self._index, input_for_connection(details, macro.text), block=False
            )
            self._pending_inputs.append(_PendingInput(macro_id, macro.cycles, now))
            return macro_id

    def _settle_pending_inputs(self, details: dict[str, Any], now: float) -> int:
        """完了した入力と前の接続に送った入力を外し、実行を待つ入力 (実行中の入力の残りを含む) の周期の数の見込みを返す。

        見込みは、controller の process が報告した完了で確かめる。経過した時間だけで減らすと、controller の process が
        遅れた分 (CPU の不足、長い macro の展開) が見込みに入らず、実際に溜まる入力が上限を超えていく。
        """
        connection = (self._index, connection_number(details))
        if connection != self._pending_connection:
            self._pending_inputs.clear()
            self._pending_connection = connection
        finished_at = 0.0
        if (finished := finished_input(details)) is not None:
            finished_id, finished_at = finished
            if any(entry.macro_id == finished_id for entry in self._pending_inputs):
                while self._pending_inputs.popleft().macro_id != finished_id:
                    pass
        if not self._pending_inputs:
            return 0
        # 先頭の入力は、送った時刻と、その前の入力が完了した時刻の遅い方に始まる。経過した分を見込みから引くが、
        # 完了の報告が無い間は、先頭の入力の見込みより多くは引かない
        head = self._pending_inputs[0]
        started_at = max(head.sent_at, finished_at)
        elapsed = min(
            max(math.floor((now - started_at) * CYCLES_PER_SECOND), 0), head.cycles
        )
        return sum(entry.cycles for entry in self._pending_inputs) - elapsed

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
        # ペアリングした直後に切断されても対象を覚えるよう、connected を見たときに限らず、nuxbt が記録した接続先を取る
        if self._switch_address is None and details and details["last_connection"]:
            self._switch_address = details["last_connection"]
            logger.info("paired with %s", self._switch_address)
        if state is ConnectionState.CONNECTED:
            # 失敗の理由は、作り直した後も接続するまで残す (作り直しは失敗を見た tick の中で起きうる)
            self._error = None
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
        if is_bonded(self._switch_address):
            logger.info("reconnecting to %s", self._switch_address)
            self._attach(reconnect_address=self._switch_address)
        elif state is not ConnectionState.CONNECTING:
            # link key が無い相手には、こちらから接続しても認証できないので、待ち受けを作って本体からの再接続を待つ。
            # 待ち受け (connecting) の間は、作り直すと本体からの接続を受けられない時間ができるので、そのまま続ける。
            logger.info("waiting for %s to reconnect", self._switch_address)
            self._attach(reconnect_address=None)
