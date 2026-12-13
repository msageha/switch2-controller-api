"""BlueZ (bluetoothd) から、アダプタと Switch の Bluetooth の状態を D-Bus で読む。"""

import logging
from dataclasses import dataclass
from typing import cast

import dbus
import dbus.exceptions
from nuxbt.agent import BLUEZ_OBJECT_PATH, SERVICE_NAME

from switch2_controller_api.errors import AdapterUnavailableError

logger = logging.getLogger(__name__)

_ADAPTER_INTERFACE = "org.bluez.Adapter1"
_DEVICE_INTERFACE = "org.bluez.Device1"
# bluetoothd は通常すぐ応答する。応答しないときに D-Bus の既定 (25 秒) まで待つと、/api/status の応答と、lock を持ったまま
# 行う問い合わせ (再接続の判断、controller を作るときのアダプタの検索) がその間止まる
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
        # proxy は作らない。proxy は bluetoothd の名前の持ち主を問い合わせ (bluetoothd が起動し直している間は、その起動を
        # 待つ)、introspection も求めるので、それぞれ D-Bus の既定の timeout まで待ちうる
        return cast(
            "_Objects",
            bus.call_blocking(
                SERVICE_NAME,
                "/",
                "org.freedesktop.DBus.ObjectManager",
                "GetManagedObjects",
                "",
                (),
                timeout=_CALL_TIMEOUT,
            ),
        )
    finally:
        bus.close()


# NamedTuple にすると、index の property が tuple.index と名前がぶつかる
@dataclass(frozen=True, slots=True, order=True)
class Adapter:
    """BlueZ のアダプタ。"""

    # D-Bus の path (/org/bluez/hciN)
    path: str
    # Bluetooth の address (英字は大文字)
    address: str

    @property
    def index(self) -> int:
        """kernel のアダプタの番号 (path の hciN の N)。"""
        return int(self.path.removeprefix(f"{BLUEZ_OBJECT_PATH}/hci"))


def find_adapter() -> Adapter:
    """
    API が使うアダプタ。アダプタが複数あれば、path の順で最初のもの。

    :raises AdapterUnavailableError: bluetoothd に問い合わせられないか、アダプタが無い
    """
    try:
        objects = _objects()
    except dbus.exceptions.DBusException as e:
        raise AdapterUnavailableError(f"cannot read BlueZ adapters: {e}") from e
    adapters = [
        Adapter(str(path), str(interfaces[_ADAPTER_INTERFACE]["Address"]).upper())
        for path, interfaces in objects.items()
        if _ADAPTER_INTERFACE in interfaces
    ]
    if not adapters:
        raise AdapterUnavailableError("no Bluetooth adapter is available")
    return min(adapters)


def _find_device(objects: _Objects, *, address: str) -> dict[str, object] | None:
    for interfaces in objects.values():
        device = interfaces.get(_DEVICE_INTERFACE)
        if device is not None and str(device["Address"]).upper() == address.upper():
            return device
    return None


def is_bonded(address: str) -> bool:
    """
    ``address`` の link key を BlueZ が保存しているか。

    :raises AdapterUnavailableError: bluetoothd に問い合わせられない
    """
    try:
        device = _find_device(_objects(), address=address)
    except dbus.exceptions.DBusException as e:
        raise AdapterUnavailableError(f"cannot read BlueZ devices: {e}") from e
    return device is not None and bool(device.get("Bonded", False))


def bluetooth_status(
    adapter_path: str | None, *, switch_address: str | None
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
        device = _find_device(objects, address=switch_address) or {}
        paired = bool(device.get("Paired", False))
        bonded = bool(device.get("Bonded", False))
        connected = bool(device.get("Connected", False))
    return BluetoothStatus(
        adapter_address=str(adapter["Address"]) if "Address" in adapter else None,
        switch_paired=paired,
        switch_bonded=bonded,
        switch_connected=connected,
    )
