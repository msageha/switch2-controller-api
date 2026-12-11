from typing import Annotated

from fastapi import APIRouter, Depends, Request
from pydantic import BaseModel, Field

from switch2_controller_api.controller import (
    Button,
    ConnectionState,
    Controller,
    Stick,
    press_macro,
    stick_macro,
    validate_macro,
)
from switch2_controller_api.settings import BLUETOOTH_ADDRESS_PATTERN


def _controller(request: Request) -> Controller:
    return request.app.state.controller


type ControllerDep = Annotated[Controller, Depends(_controller)]

router = APIRouter(prefix="/api")


class StatusResponse(BaseModel):
    state: ConnectionState
    switch_address: str | None = Field(description="再接続の対象の Switch")
    error: str | None = Field(description="直近の接続の失敗の理由")


class ReconnectRequest(BaseModel):
    switch_address: str | None = Field(
        default=None,
        pattern=BLUETOOTH_ADDRESS_PATTERN,
        description="省略すると、今の再接続の対象へ接続し直す",
    )


class PressRequest(BaseModel):
    buttons: list[Button] = Field(min_length=1, description="同時に押すボタン")
    duration: float = Field(default=0.1, gt=0, le=60, description="押し続ける秒数")


class StickRequest(BaseModel):
    stick: Stick
    x: int = Field(ge=-100, le=100, description="右が正")
    y: int = Field(ge=-100, le=100, description="上が正")
    duration: float = Field(default=0.3, gt=0, le=60, description="倒し続ける秒数")


class MacroRequest(BaseModel):
    macro: str = Field(
        min_length=1,
        max_length=65536,
        description=(
            "nuxbt の macro。1 行に同時に入れる入力と秒数を書く (例: `A B 0.1s`、`L_STICK@+100+000 0.5s`、`0.2s`)。"
            "`LOOP <回数>` と `HOLD <入力>` は続く行を字下げしてまとめる"
        ),
    )


class QueuedResponse(BaseModel):
    macro_id: str = Field(
        description="入力の列に積んだ macro の ID。Switch への到達や完了は示さない"
    )


@router.get("/health", tags=["system"])
def health() -> dict[str, str]:
    """Bluetooth には触れず、サーバーの生存だけを返す。"""
    return {"status": "ok"}


@router.get("/status", tags=["connection"])
def status(controller: ControllerDep) -> StatusResponse:
    s = controller.status()
    return StatusResponse(state=s.state, switch_address=s.switch_address, error=s.error)


@router.post("/pair", status_code=202, tags=["connection"])
def pair(controller: ControllerDep) -> StatusResponse:
    """ペアリングを待つ。Switch 2 で「コントローラー」→「持ちかた/順番を変える」を開くと接続される。"""
    controller.pair()
    return status(controller)


@router.post("/reconnect", status_code=202, tags=["connection"])
def reconnect(controller: ControllerDep, body: ReconnectRequest) -> StatusResponse:
    """登録済みの Switch へ接続し直す。Switch がスリープ中や「持ちかた/順番を変える」の画面では接続できない。"""
    controller.reconnect(body.switch_address)
    return status(controller)


@router.post("/disconnect", tags=["connection"])
def disconnect(controller: ControllerDep) -> StatusResponse:
    """接続を切り、自動の再接続も止める。"""
    controller.disconnect()
    return status(controller)


@router.post("/press", status_code=202, tags=["input"])
def press(controller: ControllerDep, body: PressRequest) -> QueuedResponse:
    return QueuedResponse(
        macro_id=controller.send_macro(
            press_macro(body.buttons, duration=body.duration)
        )
    )


@router.post("/stick", status_code=202, tags=["input"])
def stick(controller: ControllerDep, body: StickRequest) -> QueuedResponse:
    macro = stick_macro(body.stick, x=body.x, y=body.y, duration=body.duration)
    return QueuedResponse(macro_id=controller.send_macro(macro))


@router.post("/macro", status_code=202, tags=["input"])
def macro(controller: ControllerDep, body: MacroRequest) -> QueuedResponse:
    validate_macro(body.macro)
    return QueuedResponse(macro_id=controller.send_macro(body.macro))
