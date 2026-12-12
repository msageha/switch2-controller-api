"""BlueZ (bluetoothd) から、アダプタと Switch の Bluetooth の状態を D-Bus で読む。"""

import logging
from dataclasses import dataclass

import dbus
import dbus.exceptions
from nuxbt.agent import SERVICE_NAME

from switch2_controller_api.errors import AdapterUnavailableError

logger = logging.getLogger(__name__)

_ADAPTER_INTERFACE = "org.bluez.Adapter1"
_DEVICE_INTERFACE = "org.bluez.Device1"
# bluetoothd は通常すぐ応答する。応答しないときに D-Bus の既定 (25 秒) まで待つと、/api/status の応答と、lock を持ったまま
# 行う再接続の判断がその間止まる
_CALL_TIMEOUT = 2.0

type _Objects = dict[str, dict[str, dict[str, object]]]


@dataclass(frozen=True, slots=True)
class BluetoothStatus:
    adapter_address: str | None
    switch_paired: bool | None
    switch_bonded: bool | None
    switch_connected: bool | None


def _objects() -> _Objects:
    """BlueZ の D-Bus の object の path と、interface ごとの property。"""
    bus = dbus.SystemBus(private=True)
    try:
        # introspect すると、bluetoothd が応答しないときに Introspect と GetManagedObjects の 2 回分 timeout まで待つ
        manager = dbus.Interface(
            bus.get_object(SERVICE_NAME, "/", introspect=False),
            "org.freedesktop.DBus.ObjectManager",
        )
        return manager.GetManagedObjects(timeout=_CALL_TIMEOUT)
    finally:
        bus.close()


def adapter_paths() -> list[str]:
    """BlueZ が持つアダプタの D-Bus の path。

    :raises dbus.exceptions.DBusException: bluetoothd に問い合わせられない
    """
    return [
        str(path)
        for path, interfaces in _objects().items()
        if _ADAPTER_INTERFACE in interfaces
    ]


def _find_device(objects: _Objects, address: str) -> dict[str, object] | None:
    for interfaces in objects.values():
        device = interfaces.get(_DEVICE_INTERFACE)
        if device is not None and str(device["Address"]).upper() == address.upper():
            return device
    return None


def is_bonded(address: str) -> bool:
    """``address`` の link key を BlueZ が保存しているか。

    :raises AdapterUnavailableError: bluetoothd に問い合わせられない
    """
    try:
        device = _find_device(_objects(), address)
    except dbus.exceptions.DBusException as e:
        raise AdapterUnavailableError(f"cannot read BlueZ devices: {e}") from e
    return device is not None and bool(device.get("Bonded", False))


def bluetooth_status(
    adapter_path: str | None, switch_address: str | None
) -> BluetoothStatus | None:
    """アダプタと ``switch_address`` の Switch の状態。bluetoothd に問い合わせられなければ None。"""
    try:
        objects = _objects()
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
