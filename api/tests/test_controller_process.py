"""
controller の process が、失敗の理由を /api/status の error に渡す形。

controller の process は Bluetooth のアダプタと Switch が無いと公開の入口から動かせないので、command manager が controller
ごとに作るもの (nuxbt.nuxbt.ControllerServer) をこの process で作って動かし、BlueZ を偽物にする。API は controller の
process が state の errors に書いた文字列を、そのまま /api/status の error として返す。
"""

import threading

import dbus.exceptions
import nuxbt.controller.server
import nuxbt.nuxbt
import pytest
from nuxbt import PRO_CONTROLLER

# nuxbt の差し替えを当てる
import switch2_controller_api.main  # noqa: F401


class _BlueZThatCannotPowerOn:
    """アダプタの電源を入れる D-Bus の呼び出しが失敗する BlueZ。"""

    address = "01:02:03:04:05:06"

    def __init__(self, **_: object) -> None:
        pass

    def set_powered(self, _value: object) -> None:
        cause = OSError(5, "Input/output error")
        raise dbus.exceptions.DBusException(
            "org.bluez.Error.Failed: Failed to power on"
        ) from cause


def test_failure_reason_is_the_exception_type_and_message_with_its_cause(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr(nuxbt.controller.server, "BlueZ", _BlueZThatCannotPowerOn)
    state: dict[str, object] = {"state": "initializing"}
    controller = nuxbt.nuxbt.ControllerServer(
        PRO_CONTROLLER, state=state, lock=threading.Lock()
    )
    controller.run()
    assert state["state"] == "crashed"
    error = state["errors"]
    assert isinstance(error, str)
    assert "Traceback" not in error
    assert error.startswith("DBusException: org.bluez.Error.Failed: Failed to power on")
    assert "OSError: [Errno 5] Input/output error" in error
