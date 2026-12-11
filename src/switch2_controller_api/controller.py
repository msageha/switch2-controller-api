"""nuxbt で Pro Controller を模し、Switch 2 との接続と入力を受け持つ。

nuxbt の API は multiprocessing の Manager の proxy を共有するので、呼び出しは 1 つの lock で直列化する。
"""

import functools
import logging
import re
import signal
import threading
import time
from dataclasses import dataclass
from enum import StrEnum

import dbus
import dbus.exceptions
import dbus.mainloop.glib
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
from nuxbt.bluez import find_devices_by_alias

logger = logging.getLogger(__name__)

_AGENT_PATH = "/org/bluez/nuxbt_agent"
# BlueZ が Switch に付ける alias。Switch 2 もこの名前で現れる。
_SWITCH_ALIAS = "Nintendo Switch"


def _run_agent_loop() -> None:
    # nuxbt の既定 (DisplayYesNo) ではなく NoInputNoOutput で agent を登録し、
    # Switch 2 とのペアリングを確認の手順の無い Just Works で済ませる。
    dbus.mainloop.glib.DBusGMainLoop(set_as_default=True)
    bus = dbus.SystemBus()
    _agent = BlueZAgent(bus, _AGENT_PATH)
    manager = dbus.Interface(
        bus.get_object(SERVICE_NAME, BLUEZ_OBJECT_PATH), AGENT_MANAGER_INTERFACE
    )
    manager.RegisterAgent(_AGENT_PATH, "NoInputNoOutput")
    manager.RequestDefaultAgent(_AGENT_PATH)
    GLib.MainLoop().run()


# Nuxbt() は agent の process の target をこの module の global から引くので、生成より前に差し替える。
nuxbt.nuxbt.run_agent_loop = _run_agent_loop
# nuxbt (3.3.8 で確認) の controller の process は、接続を待つ間の watchdog を daemon でない thread で動かす。
# remove_controller の SIGTERM で main thread が終わっても process がその thread を待って残り、
# 残った process がアダプタを操作し続けるので、daemon thread にして SIGTERM で終わらせる。
nuxbt.controller.server.Thread = functools.partial(threading.Thread, daemon=True)


class Button(StrEnum):
    A = "a"
    B = "b"
    X = "x"
    Y = "y"
    L = "l"
    R = "r"
    ZL = "zl"
    ZR = "zr"
    PLUS = "plus"
    MINUS = "minus"
    HOME = "home"
    CAPTURE = "capture"
    L3 = "l3"
    R3 = "r3"
    UP = "up"
    DOWN = "down"
    LEFT = "left"
    RIGHT = "right"

    @property
    def macro_token(self) -> str:
        return _MACRO_TOKENS[self]


_MACRO_TOKENS = {
    Button.A: "A",
    Button.B: "B",
    Button.X: "X",
    Button.Y: "Y",
    Button.L: "L",
    Button.R: "R",
    Button.ZL: "ZL",
    Button.ZR: "ZR",
    Button.PLUS: "PLUS",
    Button.MINUS: "MINUS",
    Button.HOME: "HOME",
    Button.CAPTURE: "CAPTURE",
    Button.L3: "L_STICK_PRESS",
    Button.R3: "R_STICK_PRESS",
    Button.UP: "DPAD_UP",
    Button.DOWN: "DPAD_DOWN",
    Button.LEFT: "DPAD_LEFT",
    Button.RIGHT: "DPAD_RIGHT",
}


class Stick(StrEnum):
    LEFT = "left"
    RIGHT = "right"


_STICK_TOKENS = {Stick.LEFT: "L_STICK", Stick.RIGHT: "R_STICK"}

# nuxbt は解釈できない macro を controller の process の中で例外にし、Switch との接続を落とすので、送る前に形を検める。
_MACRO_INPUT = (
    rf"(?:{'|'.join(_MACRO_TOKENS.values())}|[LR]_STICK@[+-]\d{{3}}[+-]\d{{3}})"
)
_MACRO_LINE = re.compile(
    rf"\s*(?:#.*|LOOP \d+|HOLD(?: {_MACRO_INPUT})+|(?:{_MACRO_INPUT} )*\d+(?:\.\d+)?s)?\s*"
)


class InvalidMacroError(ValueError):
    pass


class NotConnectedError(RuntimeError):
    pass


class AdapterUnavailableError(RuntimeError):
    pass


def validate_macro(macro: str) -> None:
    """nuxbt の macro の構文 (入力と秒数の行・``LOOP``・``HOLD``・``#`` のコメント) に合わない行があれば送出する。

    :raises InvalidMacroError: 解釈できない行がある
    """
    for number, line in enumerate(macro.splitlines(), start=1):
        if not _MACRO_LINE.fullmatch(line):
            raise InvalidMacroError(f"invalid macro line {number}: {line!r}")


def press_macro(buttons: list[Button], *, duration: float) -> str:
    """``buttons`` を同時に ``duration`` 秒押して離す macro。"""
    tokens = " ".join(button.macro_token for button in buttons)
    # 押した直後の入力と区別されるよう、離した状態を 1 周期ぶん送る。
    return f"{tokens} {duration}s\n0.05s"


def stick_macro(stick: Stick, *, x: int, y: int, duration: float) -> str:
    """``stick`` を (x, y) (-100〜100、右・上が正) に ``duration`` 秒倒して戻す macro。"""
    position = f"{x:+04d}{y:+04d}"
    return f"{_STICK_TOKENS[stick]}@{position} {duration}s\n0.05s"


class ConnectionState(StrEnum):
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


class Controller:
    """Switch 2 に 1 台の Pro Controller として接続し、接続が切れたら再接続し続ける。

    再接続の対象は、設定・``reconnect`` で渡した address か、ペアリングで接続した Switch の address。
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
            self._attach()

    def reconnect(self, switch_address: str | None) -> None:
        """``switch_address`` (省略すると今の再接続の対象) の Switch へ接続し直す。

        :raises NotConnectedError: address を省略し、再接続の対象も無い
        :raises AdapterUnavailableError: Bluetooth のアダプタを使えない
        """
        with self._lock:
            address = switch_address or self._switch_address
            if address is None:
                raise NotConnectedError(
                    "no Switch to reconnect to: pair first or pass switch_address"
                )
            self._switch_address = address
            self._attach()

    def disconnect(self) -> None:
        """接続を切り、自動の再接続も止める。"""
        with self._lock:
            self._switch_address = None
            self._detach()

    def status(self) -> Status:
        with self._lock:
            return Status(
                state=self._state(),
                switch_address=self._switch_address,
                error=self._error,
            )

    def send_macro(self, macro: str) -> str:
        """macro を入力の列に積み、完了を待たずに macro の ID を返す。

        :raises NotConnectedError: Switch に接続していない
        """
        with self._lock:
            state = self._state()
            if state is not ConnectionState.CONNECTED:
                raise NotConnectedError(f"controller is {state}")
            return self._nx.macro(self._index, macro, block=False)

    def _state(self) -> ConnectionState:
        if self._index is None:
            return ConnectionState.DISCONNECTED
        controller = self._nx.state.get(self._index)
        if controller is None:
            return ConnectionState.CRASHED
        return ConnectionState(controller["state"])

    def _attach(self) -> None:
        self._detach()
        self._next_retry = time.monotonic() + self._retry_interval
        try:
            self._index = self._nx.create_controller(
                PRO_CONTROLLER, reconnect_address=self._switch_address
            )
        except (ValueError, dbus.exceptions.DBusException) as e:
            self._error = f"bluetooth adapter unavailable: {e}"
            raise AdapterUnavailableError(self._error) from e
        self._error = None

    def _detach(self) -> None:
        if self._index is None:
            return
        try:
            self._nx.remove_controller(self._index)
        except ValueError:
            # nuxbt の process が落ちた controller は state から消えていて、remove_controller が ValueError になる。
            logger.info("controller %d was already gone", self._index)
        self._index = None

    def _watch(self) -> None:
        while not self._stopped.wait(1):
            with self._lock:
                try:
                    self._tick()
                except AdapterUnavailableError:
                    logger.exception("reconnect failed")

    def _tick(self) -> None:
        state = self._state()
        if state is ConnectionState.CONNECTED:
            if self._switch_address is None:
                self._remember_paired_switch()
            return
        if state is ConnectionState.CRASHED:
            controller = (
                self._nx.state.get(self._index) if self._index is not None else None
            )
            self._error = (
                controller and controller["errors"]
            ) or "controller process exited"
        # 接続できない Switch への再接続は、nuxbt がペアリングの待ち受け (connecting) に移って待ち続けるので、
        # 一定の間隔で controller を作り直して再接続を試し続ける。
        if (
            self._switch_address is not None
            and state
            in {
                ConnectionState.DISCONNECTED,
                ConnectionState.CONNECTING,
                ConnectionState.CRASHED,
            }
            and time.monotonic() >= self._next_retry
        ):
            logger.info("reconnecting to %s", self._switch_address)
            self._attach()

    def _remember_paired_switch(self) -> None:
        addresses = find_devices_by_alias(_SWITCH_ALIAS)
        if len(addresses) == 1:
            self._switch_address = addresses[0]
            logger.info("paired with %s", self._switch_address)
        else:
            self._error = f"cannot tell which Switch was paired from {addresses}: reconnect with switch_address"
