from typing import Annotated, Any, cast

from fastapi import APIRouter, Depends, Request
from pydantic import (
    BaseModel,
    ConfigDict,
    Field,
    StringConstraints,
    ValidateAs,
    field_validator,
)
from pydantic.json_schema import SkipJsonSchema

from switch2_controller_api.controller import (
    MAX_PENDING_INPUT_SECONDS,
    ConnectionMode,
    ConnectionState,
    Controller,
)
from switch2_controller_api.macro import (
    MAX_STEP_SECONDS,
    MAX_STEPS,
    Button,
    Macro,
    Stick,
    compile_macro,
    press_macro,
    stick_macro,
)
from switch2_controller_api.settings import (
    BLUETOOTH_ADDRESS_PATTERN,
    MIN_RETRY_INTERVAL,
)


def _controller(request: Request) -> Controller:
    return cast("Controller", request.app.state.controller)


type ControllerDep = Annotated[Controller, Depends(_controller)]

router = APIRouter(prefix="/api")


class BluetoothStatusResponse(BaseModel):
    model_config = ConfigDict(from_attributes=True)

    adapter_address: str | None = Field(
        description="使っているアダプタの address。controller が無いとき (作る前と /api/disconnect の後) は null"
    )
    switch_paired: bool | None = Field(
        description="BlueZ が再接続の対象とペアリングしているか。対象が無いときは null"
    )
    switch_bonded: bool | None = Field(
        description=(
            "再接続の対象の link key を、この API か BlueZ が保存しているか。true なら、切断の後に nuxbt の再接続 (最大 2 回) が"
            f"失敗しても、こちらから再接続を試し続ける (失敗した直後は {MIN_RETRY_INTERVAL:.0f} 秒の間隔から始め、続けて失敗する"
            f"たびに倍にして RETRY_INTERVAL まで延ばし、接続するか /api/reconnect を受けると {MIN_RETRY_INTERVAL:.0f} 秒から"
            "数え直す)。false なら Switch からの接続を待ち受ける。"
            "Switch 2 はペアリングで No Bonding を指定するので BlueZ は link key を保存しないが、この API はペアリングで決まった key を"
            "保存する。対象が無いときは null"
        )
    )
    switch_connected: bool | None = Field(
        description="再接続の対象と Bluetooth でつながっているか。対象が無いときは null"
    )


class StatusResponse(BaseModel):
    model_config = ConfigDict(from_attributes=True)

    state: ConnectionState
    mode: ConnectionMode
    switch_address: str | None = Field(
        description="再接続の対象の Switch (英字は大文字)。/api/pair の後に最初に接続した Switch か、/api/reconnect で渡した address に替わる"
    )
    error: str | None = Field(
        description=(
            "直近の接続の失敗の理由。controller の process が例外で終わったときは、例外の型と message "
            "(原因の例外を ` <- ` でつなぐ)。Switch に接続すると null に戻る"
        )
    )
    player: int | None = Field(
        description="Switch が割り当てた player 番号 (1〜4)。接続していなければ null"
    )
    pending_input_seconds: float = Field(
        description=(
            "実行中と実行を待つ入力が終わるまでの見込みの秒数。接続していなければ 0。"
            f"{MAX_PENDING_INPUT_SECONDS:.0f} を超えている間、入力は 429 で断られる"
        )
    )
    input_epoch: str | None = Field(
        description=(
            "入力を送ってよい状態の識別子。接続が替わったとき (同じ Switch への再接続と API の起動し直しを含む) と、"
            "/api/clear で入力を止めたときに変わる。入力に付けて送ると、その後に変わっていれば送らずに 409 を返す。"
            "接続していなければ null"
        )
    )
    bluetooth: BluetoothStatusResponse | None = Field(
        description=(
            "BlueZ から読んだ状態 (switch_bonded は、この API が残した link key も含む)。bluetoothd に問い合わせられないときは null"
        )
    )


class ReconnectRequest(BaseModel):
    switch_address: str | None = Field(
        default=None,
        pattern=BLUETOOTH_ADDRESS_PATTERN,
        description="省略すると、今の再接続の対象へ接続し直す",
    )


class _InputRequest(BaseModel):
    # 確かめないのは省いたときだけにする。null は接続していないときに読んだ値で、それを付けた入力を照合せずに積むと、
    # その後に接続した Switch へ届く
    input_epoch: str | SkipJsonSchema[None] = Field(
        default=None,
        description=(
            "入力を作ったときに読んだ input_epoch (/api/status か /api/clear の応答)。今の値と違えば、送らずに 409 を返す"
            " (入力を作った後に接続が替わったか、入力が止められた)。省くと確かめない。null は受け付けない"
        ),
    )

    @field_validator("input_epoch", mode="before")
    @classmethod
    def _reject_null(cls, value: object) -> object:
        if value is None:
            raise ValueError(
                "input_epoch must be a string; omit it to send without the check"
            )
        return value


class PressRequest(_InputRequest):
    buttons: list[Button] = Field(min_length=1, description="同時に押すボタン")
    duration: float = Field(
        default=0.1, gt=0, le=MAX_STEP_SECONDS, description="押し続ける秒数"
    )


class StickRequest(_InputRequest):
    stick: Stick = Field(description="倒すスティック")
    x: int = Field(ge=-100, le=100, description="右が正")
    y: int = Field(ge=-100, le=100, description="上が正")
    duration: float = Field(
        default=0.3, gt=0, le=MAX_STEP_SECONDS, description="倒し続ける秒数"
    )


class MacroRequest(_InputRequest):
    # 書式の誤りを、ほかの検証の誤りと同じ形の 422 で返すよう、文字列として検証した後に組み直す
    macro: Annotated[
        Macro,
        ValidateAs(
            Annotated[str, StringConstraints(min_length=1, max_length=65536)],
            compile_macro,
        ),
    ] = Field(
        description=(
            "1 行に、同時に入れる入力と、それを続ける秒数を書く (例: `A B 0.1s`、`L_STICK@+100-050 0.5s`、待つだけなら `0.2s`)。"
            "入力は A B X Y L R ZL ZR PLUS MINUS HOME CAPTURE L_STICK_PRESS R_STICK_PRESS DPAD_UP DPAD_DOWN DPAD_LEFT DPAD_RIGHT と、"
            "`L_STICK@`・`R_STICK@` に x と y (右・上が正、±100 まで) を符号付きの 3 桁で付けたもの。"
            "1 行に同じボタンを重ねて書くと 1 回書いたのと同じで、同じスティックを重ねて書くと後に書いた値を使う。"
            "`LOOP <回数>` は続く行を回数 (0〜99999) だけ繰り返し、`HOLD <入力>` は続く行の間その入力を押し続ける (前後に、その入力だけの 0.05 秒の行が入る)。"
            "同じスティックを HOLD と続く行の両方で指定すると、続く行の値を使う。"
            "続く行はそれより深く字下げ (空白かタブ) し、同じ段の行は同じ字下げにする。入れ子は 16 段まで。"
            "語は空白かタブで区切る (いくつ続けてもよい)。行末の空白・タブと、空の行は無視する。"
            "`#` で始まる行 (前に字下げがあってもよい) はコメントとして無視する。"
            "改行は LF か CRLF に限り、コメント以外の行は表示できる ASCII 文字とタブに限る。"
            f"秒数は小数 3 桁・1 行 {MAX_STEP_SECONDS} 秒まで。"
            "最後の行で入力を押したままなら、続けて送った入力とつながらないよう 0.05 秒離す行を足す。"
            f"LOOP と HOLD を展開した後の行数は、足した行を含めて 1〜{MAX_STEPS} 行"
        ),
    )


class QueuedResponse(BaseModel):
    macro_id: str = Field(
        description="入力の列に積んだ macro の ID。Switch への到達や完了は示さない"
    )


class ClearRequest(_InputRequest):
    pass


class ClearResponse(BaseModel):
    input_epoch: str | None = Field(
        description="止めた後の input_epoch。この後に作る入力に付ける。接続していなければ null"
    )


class ErrorResponse(BaseModel):
    detail: str = Field(description="失敗の理由")


_INPUT_NOT_ACCEPTED: dict[int | str, dict[str, Any]] = {
    409: {
        "model": ErrorResponse,
        "description": "Switch に接続していない。または input_epoch が今の値と違う",
    },
    429: {
        "model": ErrorResponse,
        "description": (
            f"実行を待つ入力が {MAX_PENDING_INPUT_SECONDS:.0f} 秒分を超えている。"
            "Retry-After の秒数だけ待って送り直すか、/api/clear で捨てる"
            " (clear すると input_epoch が変わるので、input_epoch を付けるなら clear の応答の値で入力を作り直す)"
        ),
        "headers": {
            "Retry-After": {
                "description": "入力を受け付けられるようになるまでの見込みの秒数",
                "schema": {"type": "integer"},
            }
        },
    },
}


# ほかの endpoint は thread pool で動き、Controller の lock を待つ要求が pool を使い切ると待たされるので、event loop で返す
@router.get("/health", tags=["system"])
async def health() -> dict[str, str]:
    """Bluetooth には触れず、サーバーの生存だけを返す。"""
    return {"status": "ok"}


@router.get("/status", tags=["connection"])
def status(controller: ControllerDep) -> StatusResponse:
    return StatusResponse.model_validate(controller.status())


@router.post(
    "/pair",
    status_code=202,
    tags=["connection"],
    response_description=(
        "待ち受けの今の状態。作る途中で controller の process が終わったときは state が crashed で、error に理由がある"
        " (RETRY_INTERVAL ごとに作り直す)"
    ),
    responses={
        503: {
            "model": ErrorResponse,
            "description": (
                "bluetoothd に問い合わせられないか、使えるアダプタが無いか、kernel が再接続の対象との接続の切断や link key の"
                "戻しに失敗し、待ち受けを作り始められない。今の接続は切り、mode は pairing のまま、RETRY_INTERVAL ごとに待ち受けを"
                "作り直す"
            ),
        }
    },
)
def pair(controller: ControllerDep) -> StatusResponse:
    """
    今の接続を切ってペアリングを待つ (mode は pairing)。Switch 2 で「コントローラー」→「持ちかた/順番を変える」を開くと接続される。

    最初に接続した Switch を再接続の対象にする。それまでは今の対象を残し、待ち受けが落ちたら作り直す。
    """
    controller.pair()
    return status(controller)


@router.post(
    "/reconnect",
    status_code=202,
    tags=["connection"],
    response_description=(
        "再接続か待ち受けの今の状態。作る途中で controller の process が終わったときは state が crashed で、error に理由がある"
        " (RETRY_INTERVAL 秒以内に作り直す)"
    ),
    responses={
        409: {
            "model": ErrorResponse,
            "description": (
                "switch_address を省いたが再接続の対象が無い。または Switch に接続していて、接続し直す相手の link key が無い "
                "(先に /api/disconnect を送る)"
            ),
        },
        503: {
            "model": ErrorResponse,
            "description": (
                "bluetoothd に問い合わせられないか、使えるアダプタが無いか、kernel が対象との接続の切断や link key の戻しに"
                "失敗した。link key の有無を問い合わせられなかったときは、何も変えない。controller を作り始められなかったときは、"
                "今の接続を切り、対象と mode を変えたうえで、RETRY_INTERVAL ごとに作り直す"
            ),
        },
    },
)
def reconnect(
    *, controller: ControllerDep, body: ReconnectRequest | None = None
) -> StatusResponse:
    """
    再接続の対象の Switch へ接続し直し、mode を reconnect に戻す。body は省略できる。

    switch_address を渡すと、その Switch を再接続の対象にする。
    link key を保存している Switch (API が使うアダプタでのペアリングで API が受け取った key か、BlueZ が保存した key がある
    Switch。API が起動し直しても残るのは、再接続の対象の key だけ) へは、こちらから接続し直す。
    Switch がスリープ中や「持ちかた/順番を変える」の画面では接続できない。保存していない Switch には、こちらから接続せず、
    本体からの再接続を待ち受け直す。
    接続していると、今の接続を切って本体から接続してくるまで操作できなくなるので、409 で断る。
    """
    controller.reconnect(body.switch_address if body is not None else None)
    return status(controller)


@router.post("/disconnect", tags=["connection"])
def disconnect(controller: ControllerDep) -> StatusResponse:
    """接続を切り、/api/reconnect か /api/pair を送るまで接続しない (mode は stopped)。再接続の対象は残す。"""
    controller.disconnect()
    return status(controller)


@router.post("/press", status_code=202, tags=["input"], responses=_INPUT_NOT_ACCEPTED)
def press(*, controller: ControllerDep, body: PressRequest) -> QueuedResponse:
    return QueuedResponse(
        macro_id=controller.send_macro(
            press_macro(body.buttons, duration=body.duration),
            input_epoch=body.input_epoch,
        )
    )


@router.post("/stick", status_code=202, tags=["input"], responses=_INPUT_NOT_ACCEPTED)
def stick(*, controller: ControllerDep, body: StickRequest) -> QueuedResponse:
    macro = stick_macro(body.stick, x=body.x, y=body.y, duration=body.duration)
    return QueuedResponse(
        macro_id=controller.send_macro(macro, input_epoch=body.input_epoch)
    )


@router.post("/macro", status_code=202, tags=["input"], responses=_INPUT_NOT_ACCEPTED)
def macro(*, controller: ControllerDep, body: MacroRequest) -> QueuedResponse:
    return QueuedResponse(
        macro_id=controller.send_macro(body.macro, input_epoch=body.input_epoch)
    )


@router.post(
    "/clear",
    status_code=202,
    tags=["input"],
    responses={
        409: {
            "model": ErrorResponse,
            "description": (
                "input_epoch が今の値と違う (読んだ後に止められたか、接続が替わった。接続していないときを含む)。止めずに断る"
            ),
        }
    },
)
def clear(
    *, controller: ControllerDep, body: ClearRequest | None = None
) -> ClearResponse:
    """
    実行中と待ち行列の入力を捨て、押している入力を離す。接続は保つ。input_epoch が変わるので、止める前に作った入力は
    input_epoch を付けて送ると断られる。body は省略できる。

    input_epoch を付けると、その値のときだけ止める。止めたかが分からない失敗 (応答が届かない等) の後に同じ値で送り直すと、
    前の要求が処理済みなら 409、まだなら止め、後から届いた前の要求は値が合わずに何もしない。

    Switch に接続していなければ何もせず、input_epoch を null で返す (積んだ入力は切断のときに捨てている)。input_epoch を
    付けていれば 409 を返す。
    """
    return ClearResponse(
        input_epoch=controller.clear_input(
            input_epoch=body.input_epoch if body is not None else None
        )
    )
