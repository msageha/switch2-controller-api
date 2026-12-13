"""systemd に service の状態を知らせる (sd_notify)。"""

import os
import socket


def notify(state: str) -> None:
    """
    systemd が通知の socket を渡していれば ``state`` を送る。systemd の外で動かしているときは何もしない。

    :raises OSError: 通知の socket に送れない
    """
    address = os.environ.get("NOTIFY_SOCKET", "")
    if not address:
        return
    if address.startswith("@"):
        address = "\0" + address[1:]
    with socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM) as sock:
        sock.sendto(state.encode(), address)
