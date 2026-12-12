"""controller (nuxbt の ControllerServer) が、失敗の理由を /api/status の error に渡す形と、command manager の process で
作られるときに D-Bus の保留中の呼び出しを残さないこと。

controller の process と command manager は Bluetooth のアダプタと Switch が無いと公開の入口から動かせず、command manager に
残る呼び出し (controller を作るたびに増える memory) は HTTP からは見えないので、nuxbt の ControllerServer をこの process で
直接作り、BlueZ と D-Bus の接続を偽物にする。proxy は dbus-python の本物を使い、ControllerServer が使う dbus-python の
非公開の属性が今の版にもあることも確かめる。API は ControllerServer が state の errors に書いた文字列を、そのまま
/api/status の error として返す。
"""

import threading
from collections.abc import Callable

import dbus
import dbus.exceptions
import dbus.proxies
import nuxbt.controller.server
import pytest
from nuxbt import PRO_CONTROLLER

# nuxbt の差し替えを当てる
import switch2_controller_api.main  # noqa: F401

_ADAPTER_PATH = "/org/bluez/hci0"


class _PendingIntrospection:
    """proxy が送った introspection の、応答を待っている呼び出し (``dbus.lowlevel.PendingCall`` の代わり)。"""

    def __init__(self, bus: "_Bus", reply_handler: Callable[[str], None]) -> None:
        self._bus = bus
        self._reply_handler = reply_handler

    def block(self) -> None:
        # 届いている bluetoothd の応答 (interface を持たない object の introspection) を処理する
        self._bus.pending.remove(self)
        self._reply_handler("<node/>")

    def cancel(self) -> None:
        self._bus.pending.remove(self)


class _Bus:
    """bluetoothd に接続しない D-Bus の接続。libdbus と同じく、呼び出しは応答を処理するか取り消すまで保留中として持つ。"""

    def __init__(self) -> None:
        self.pending: list[_PendingIntrospection] = []
        self.closed = False

    def get_object(
        self, bus_name: str, object_path: str, *, introspect: bool = True
    ) -> dbus.proxies.ProxyObject:
        return dbus.proxies.ProxyObject(
            self, bus_name, object_path, introspect=introspect
        )

    def activate_name_owner(self, bus_name: str) -> str:
        return bus_name

    def call_async(
        self,
        _bus_name: str,
        _object_path: str,
        _interface: str,
        _method: str,
        _signature: str,
        _args: tuple[object, ...],
        reply_handler: Callable[[str], None],
        _error_handler: Callable[[Exception], None],
        **_: object,
    ) -> _PendingIntrospection:
        call = _PendingIntrospection(self, reply_handler)
        self.pending.append(call)
        return call

    def close(self) -> None:
        self.closed = True


class _BusWithoutBluetoothdAfterTheFirstProxy(_Bus):
    """1 つ目の proxy を作った後に bluetoothd が終わり、2 つ目からは bus の名前の持ち主を探せない接続。"""

    def get_object(
        self, bus_name: str, object_path: str, *, introspect: bool = True
    ) -> dbus.proxies.ProxyObject:
        if self.pending:
            raise dbus.exceptions.DBusException(
                f"org.freedesktop.DBus.Error.NameHasNoOwner: {bus_name} has no owner"
            )
        return super().get_object(bus_name, object_path, introspect=introspect)


class _BlueZ:
    """nuxbt の BlueZ と同じく、introspection を求める 3 つの proxy を作る BlueZ。"""

    address = "01:02:03:04:05:06"

    def __init__(self, bus: _Bus) -> None:
        self.bus = bus
        self.device = dbus.Interface(
            bus.get_object("org.bluez", _ADAPTER_PATH),
            "org.freedesktop.DBus.Properties",
        )
        self.profile_manager = dbus.Interface(
            bus.get_object("org.bluez", "/org/bluez"), "org.bluez.ProfileManager1"
        )
        self.adapter = dbus.Interface(
            bus.get_object("org.bluez", _ADAPTER_PATH), "org.bluez.Adapter1"
        )


class _BlueZThatCannotPowerOn(_BlueZ):
    """アダプタの電源を入れる D-Bus の呼び出しが失敗する BlueZ。"""

    def set_powered(self, _value: object) -> None:
        cause = OSError(5, "Input/output error")
        raise dbus.exceptions.DBusException(
            "org.bluez.Error.Failed: Failed to power on"
        ) from cause


class _BlueZThatCannotReadTheAddress(_BlueZ):
    """アダプタの address を読む D-Bus の呼び出しが失敗する BlueZ。"""

    @property
    def address(self) -> str:
        raise dbus.exceptions.DBusException(
            "org.freedesktop.DBus.Error.NoReply: bluetoothd does not answer"
        )


def _create_controller(
    monkeypatch: pytest.MonkeyPatch,
    bluez: type[_BlueZ],
    bus: _Bus,
    state: dict[str, object],
) -> nuxbt.controller.server.ControllerServer:
    monkeypatch.setattr(nuxbt.controller.server, "BlueZ", lambda **_: bluez(bus))
    return nuxbt.controller.server.ControllerServer(
        PRO_CONTROLLER, state=state, lock=threading.Lock()
    )


def test_failure_reason_is_the_exception_type_and_message_with_its_cause(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    state: dict[str, object] = {"state": "initializing"}
    server = _create_controller(monkeypatch, _BlueZThatCannotPowerOn, _Bus(), state)
    server.run()
    assert state["state"] == "crashed"
    error = state["errors"]
    assert isinstance(error, str)
    assert "Traceback" not in error
    assert error.startswith("DBusException: org.bluez.Error.Failed: Failed to power on")
    assert "OSError: [Errno 5] Input/output error" in error


def test_controller_created_in_the_command_manager_leaves_no_pending_call(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    bus = _Bus()
    _create_controller(monkeypatch, _BlueZ, bus, {"state": "initializing"})
    assert bus.pending == []
    # 接続は fork した controller の process が使うので、閉じない
    assert not bus.closed


def test_controller_that_fails_while_being_created_leaves_no_pending_call_and_closes_the_connection(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    bus = _Bus()
    with pytest.raises(dbus.exceptions.DBusException, match="does not answer"):
        _create_controller(
            monkeypatch, _BlueZThatCannotReadTheAddress, bus, {"state": "initializing"}
        )
    assert bus.pending == []
    assert bus.closed


def test_controller_whose_bluez_fails_while_being_created_leaves_no_pending_call_and_closes_the_connection(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    bus = _BusWithoutBluetoothdAfterTheFirstProxy()
    # nuxbt の BlueZ (本物) が、この接続で proxy を作る
    monkeypatch.setattr(dbus, "SystemBus", lambda: bus)
    with pytest.raises(dbus.exceptions.DBusException, match="has no owner"):
        nuxbt.controller.server.ControllerServer(
            PRO_CONTROLLER, state={"state": "initializing"}, lock=threading.Lock()
        )
    assert bus.pending == []
    assert bus.closed
