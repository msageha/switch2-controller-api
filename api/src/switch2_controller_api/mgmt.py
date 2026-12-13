"""
Linux kernel の Bluetooth の管理 interface (MGMT) で、ペアリングで決まった link key を受け取って kernel に戻し、Switch との
接続を切る。

Switch 2 はペアリングで No Bonding を指定するので、kernel は link key を一時のものとして接続が切れると消し、bluetoothd も
保存しない。Switch 2 は key を覚えているので、API が受け取った key を残して接続の前に kernel に戻せば、認証できる。
kernel は link key を CAP_NET_ADMIN を持つ socket (trusted) にしか知らせず、命令もその socket でしか受け付けない。
"""

import ctypes
import logging
import os
import socket
import struct
import time
from collections.abc import Iterator
from pathlib import Path
from typing import NamedTuple, cast

from pydantic import BaseModel, ConfigDict, Field

from switch2_controller_api.errors import AdapterUnavailableError

logger = logging.getLogger(__name__)

# MGMT の socket の bind 先 (Linux の include/net/bluetooth/hci_sock.h)
_HCI_DEV_NONE = 0xFFFF
_HCI_CHANNEL_CONTROL = 3
_CAP_NET_ADMIN = 12
# MGMT の packet の header: 命令か event の code・アダプタの番号・parameter の長さ (いずれも little endian)
_HEADER = struct.Struct("<HHH")
_EV_COMMAND_COMPLETE = 0x0001
_EV_COMMAND_STATUS = 0x0002
_EV_NEW_LINK_KEY = 0x0009
_EV_DEVICE_UNPAIRED = 0x0016
_OP_LOAD_LINK_KEYS = 0x0012
_OP_DISCONNECT = 0x0014
# MGMT の命令の status
_STATUS_SUCCESS = 0x00
_STATUS_NOT_CONNECTED = 0x02
_STATUS_DISCONNECTED = 0x0E
_STATUS_NOT_POWERED = 0x0F
# Command Complete・Command Status の parameter の先頭: 応答した命令の code と status
_COMMAND_RESULT = struct.Struct("<HB")
# struct mgmt_addr_info: 相手の address (byte 順は逆)・address の種類
_ADDRESS_INFO = struct.Struct("<6sB")
# struct mgmt_link_key_info: mgmt_addr_info・key の種類・key・PIN の長さ
_LINK_KEY_INFO = struct.Struct("<6sBB16sB")
_ADDRESS_TYPE_BR_EDR = 0
# kernel が Load Link Keys で受け付ける link key の種類の上限と、受け付けても捨てる debug combination key
_MAX_KEY_TYPE = 0x08
_DEBUG_COMBINATION_KEY = 0x03
# New Link Key の parameter は、store hint (kernel が key を保存すべきと見たか) の 1 byte の後に link key が続く
_NEW_LINK_KEY_INFO_OFFSET = _HEADER.size + 1
# Load Link Keys の parameter の先頭: debug key を使うか・key の数
_LOAD_LINK_KEYS = struct.Struct("<BH")
# kernel は MGMT の命令にすぐ応答する。切断の命令には相手との接続が切れてから応答し、相手が応答しなければ 2 秒で打ち切って
# 応答するので、それより長く待つ
_COMMAND_TIMEOUT = 5.0
# 受け取る packet の上限。link key の event (32 byte) より長い event は使わないので、切り詰められてもよい
_PACKET_SIZE = 1024


class LinkKey(BaseModel):
    """ペアリングで決まった BR/EDR の link key。"""

    # 検証の誤りの message に、key の値を含めない
    model_config = ConfigDict(frozen=True, hide_input_in_errors=True)

    key_type: int = Field(
        ge=0, le=_MAX_KEY_TYPE, description="link key の種類 (HCI の Key_Type)"
    )
    value: str = Field(
        pattern=r"^[0-9A-F]{32}$",
        repr=False,
        description="link key の 16 byte を、HCI と同じ byte 順に 16 進で書いたもの",
    )
    pin_length: int = Field(
        ge=0, le=16, description="ペアリングで使った PIN の長さ。PIN を使わなければ 0"
    )


class LinkKeyEvent(NamedTuple):
    """kernel が持つ link key の変化。"""

    adapter_index: int
    # 相手の address (英字は大文字)
    address: str
    # ペアリングで決まった key。None なら、kernel が key を消した (Unpair Device。bluetoothd は一時のペアリングを、接続が
    # 切れると解く)
    key: LinkKey | None


class LinkKeyEvents:
    """
    kernel の link key の変化 (``LinkKeyEvent``) を、起きた順に返す iterator。

    ``close`` の後、iterator は 1 秒以内に終わる。

    :raises PermissionError: CAP_NET_ADMIN が無い (kernel は key を知らせない)
    :raises OSError: MGMT の socket を開けない (kernel が Bluetooth に対応していない等)
    """

    def __init__(self) -> None:
        self._socket = _open_control_socket()
        self._closed = False

    def __iter__(self) -> Iterator[LinkKeyEvent]:
        with self._socket:
            while True:
                closed = self._closed
                # close() の後に recv の待ちから戻れるよう、1 秒ごとに戻る。close() の後は、それまでに届いた event を読み切って
                # から終える (終わる間際にペアリングで決まった key も残すため)
                self._socket.settimeout(0.0 if closed else 1.0)
                try:
                    packet = self._socket.recv(_PACKET_SIZE)
                except (TimeoutError, BlockingIOError):
                    if closed:
                        return
                    continue
                code, index, _ = _HEADER.unpack_from(packet)
                if code == _EV_DEVICE_UNPAIRED:
                    address, address_type = _ADDRESS_INFO.unpack_from(
                        packet, _HEADER.size
                    )
                    if address_type == _ADDRESS_TYPE_BR_EDR:
                        yield LinkKeyEvent(index, _address_text(address), None)
                    continue
                if code != _EV_NEW_LINK_KEY:
                    continue
                address, address_type, key_type, value, pin_length = (
                    _LINK_KEY_INFO.unpack_from(packet, _NEW_LINK_KEY_INFO_OFFSET)
                )
                if address_type != _ADDRESS_TYPE_BR_EDR:
                    continue
                if key_type > _MAX_KEY_TYPE or key_type == _DEBUG_COMBINATION_KEY:
                    # 残しても kernel に戻せないので、再接続には使えない
                    logger.warning(
                        "ignored the link key for %s: the kernel does not restore keys of type 0x%02x",
                        _address_text(address),
                        key_type,
                    )
                    continue
                yield LinkKeyEvent(
                    index,
                    _address_text(address),
                    LinkKey(
                        key_type=key_type,
                        value=value.hex().upper(),
                        pin_length=pin_length,
                    ),
                )

    def close(self) -> None:
        self._closed = True


def load_link_key(adapter_index: int, *, address: str, key: LinkKey) -> None:
    """
    kernel が持つ ``adapter_index`` のアダプタの link key の一覧を、``address`` の機器の ``key`` だけにする。

    kernel は一覧を置き換えるので、ほかの機器の key は bluetoothd が起動し直すまで使えなくなる (アダプタはこの API の専用)。

    :raises AdapterUnavailableError: MGMT の socket を使えないか、kernel が key を受け付けない (アダプタが無い等)
    """
    parameters = _LOAD_LINK_KEYS.pack(0, 1) + _LINK_KEY_INFO.pack(
        _address_octets(address),
        _ADDRESS_TYPE_BR_EDR,
        key.key_type,
        bytes.fromhex(key.value),
        key.pin_length,
    )
    status = _run_command(
        adapter_index,
        opcode=_OP_LOAD_LINK_KEYS,
        parameters=parameters,
        action="restore the link key",
    )
    if status != _STATUS_SUCCESS:
        raise AdapterUnavailableError(
            f"cannot restore the link key: the kernel answered MGMT status 0x{status:02x}"
        )


def disconnect(adapter_index: int, *, address: str) -> None:
    """
    ``adapter_index`` のアダプタと ``address`` の機器の接続 (ACL) が残っていれば切る。kernel は接続が切れてから応答する。

    :raises AdapterUnavailableError: MGMT の socket を使えないか、kernel が期限までに切れない
    """
    status = _run_command(
        adapter_index,
        opcode=_OP_DISCONNECT,
        parameters=_ADDRESS_INFO.pack(_address_octets(address), _ADDRESS_TYPE_BR_EDR),
        action=f"disconnect {address}",
    )
    # 接続が無いとき (MGMT の仕様は Not Connected、kernel 6.12 は Disconnected を返す) と、電源の入っていないアダプタ
    # (接続が無い) は、切るものが無い
    if status not in {
        _STATUS_SUCCESS,
        _STATUS_NOT_CONNECTED,
        _STATUS_DISCONNECTED,
        _STATUS_NOT_POWERED,
    }:
        raise AdapterUnavailableError(
            f"cannot disconnect {address}: the kernel answered MGMT status 0x{status:02x}"
        )


def _address_octets(address: str) -> bytes:
    """``AA:BB:CC:DD:EE:FF`` の address を、MGMT と HCI の byte 順 (逆順) にしたもの。"""
    return bytes.fromhex(address.replace(":", ""))[::-1]


def _address_text(octets: bytes) -> str:
    """MGMT と HCI の byte 順 (逆順) の address を、``AA:BB:CC:DD:EE:FF`` にしたもの。"""
    return ":".join(f"{octet:02X}" for octet in reversed(octets))


def _run_command(
    adapter_index: int, *, opcode: int, parameters: bytes, action: str
) -> int:
    """
    MGMT の命令を送り、kernel が返した status を返す。

    :raises AdapterUnavailableError: MGMT の socket を使えないか、kernel が期限までに応答しない。message は ``action`` で始まる
    """
    try:
        with _open_control_socket() as control:
            deadline = time.monotonic() + _COMMAND_TIMEOUT
            control.send(
                _HEADER.pack(opcode, adapter_index, len(parameters)) + parameters
            )
            while True:
                # この socket にもほかの event が届くので、期限は応答の待ち全体にかける
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    raise TimeoutError("the kernel did not answer")
                control.settimeout(remaining)
                packet = control.recv(_PACKET_SIZE)
                code, index, _ = _HEADER.unpack_from(packet)
                if index != adapter_index or code not in {
                    _EV_COMMAND_COMPLETE,
                    _EV_COMMAND_STATUS,
                }:
                    continue
                replied, status = _COMMAND_RESULT.unpack_from(packet, _HEADER.size)
                if replied == opcode:
                    return cast("int", status)
    except OSError as e:
        raise AdapterUnavailableError(f"cannot {action}: {e}") from e


class _SockaddrHci(ctypes.Structure):
    _fields_ = (
        ("family", ctypes.c_ushort),
        ("device", ctypes.c_ushort),
        ("channel", ctypes.c_ushort),
    )


_libc = ctypes.CDLL(None, use_errno=True)


def _open_control_socket() -> socket.socket:
    # 権限が無くても bind はでき、kernel は key を黙って知らせず、戻す命令を断るだけなので、先に確かめる
    if not _has_capability(_CAP_NET_ADMIN):
        raise PermissionError(
            "CAP_NET_ADMIN is required to receive and restore Bluetooth link keys"
        )
    control = socket.socket(
        socket.AF_BLUETOOTH, socket.SOCK_RAW | socket.SOCK_CLOEXEC, socket.BTPROTO_HCI
    )
    # Python 3.13 の socket は、HCI の socket の bind で channel を指定できないので、bind(2) を直接呼ぶ
    address = _SockaddrHci(socket.AF_BLUETOOTH, _HCI_DEV_NONE, _HCI_CHANNEL_CONTROL)
    if _libc.bind(control.fileno(), ctypes.byref(address), ctypes.sizeof(address)):
        error = ctypes.get_errno()
        control.close()
        raise OSError(error, os.strerror(error))
    return control


def _has_capability(capability: int) -> bool:
    for line in Path("/proc/self/status").read_text(encoding="ascii").splitlines():
        if line.startswith("CapEff:"):
            return bool(int(line.split()[1], 16) >> capability & 1)
    return False
