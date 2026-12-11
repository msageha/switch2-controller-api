"""FastAPI アプリ。Controller の起動と停止と、ブラウザ経由の要求と大きな body の拒否と、例外から HTTP の応答への変換を行う。"""

import ipaddress
import logging
import math
from collections.abc import AsyncGenerator, Awaitable, Callable
from contextlib import asynccontextmanager
from urllib.parse import urlsplit

from fastapi import FastAPI, Request, Response
from fastapi.encoders import jsonable_encoder
from fastapi.exceptions import RequestValidationError
from fastapi.responses import JSONResponse

from switch2_controller_api.api import router
from switch2_controller_api.controller import Controller
from switch2_controller_api.errors import (
    AdapterUnavailableError,
    InputBacklogError,
    NotConnectedError,
)
from switch2_controller_api.settings import settings

# uvicorn は自分の logger しか設定しないので、この API と nuxbt のログを出すために root に handler を置く。
logging.basicConfig(level=logging.INFO, format="%(levelname)s %(name)s: %(message)s")

# body の大きさの上限 (byte)。受け付ける最大の macro (65,536 文字) は、JSON で 1 文字を最大の 12 byte (surrogate pair の
# \uXXXX 2 つ) で書いても収まる
_MAX_BODY_SIZE = 1024 * 1024
# 状態を変えない method。別の origin のページから送られても、応答はブラウザがそのページに読ませない
_SAFE_METHODS = frozenset({"GET", "HEAD", "OPTIONS"})


@asynccontextmanager
async def lifespan(app: FastAPI) -> AsyncGenerator[None]:
    controller = Controller(
        switch_address=settings.switch_address, retry_interval=settings.retry_interval
    )
    controller.start()
    app.state.controller = controller
    try:
        yield
    finally:
        controller.close()


app = FastAPI(
    title="Switch 2 Controller API",
    description="Bluetooth で Pro Controller を模し、Nintendo Switch 2 に入力を送る API。",
    lifespan=lifespan,
    max_body_size=_MAX_BODY_SIZE,
)
app.include_router(router)


@app.middleware("http")
async def reject_cross_site_and_oversized_requests(
    request: Request, call_next: Callable[[Request], Awaitable[Response]]
) -> Response:
    # DNS rebinding では、ブラウザは攻撃者の名前を Host に入れ、攻撃者のページと同じ origin として API に送る。
    # IP アドレスは攻撃者の持つ名前になりえないので、名前は設定したものだけを受け付ける
    if not _is_allowed_host(request.headers.get("host")):
        return JSONResponse(
            status_code=400,
            content={"detail": "host name is not allowed; add it to ALLOWED_HOSTS"},
        )
    # 別の origin のページは、form や body の無い POST を preflight なしで送れる (CSRF)。ブラウザはそうした要求に
    # Origin を付けるので、API 自身の origin と違えば断る。Origin を付けない client (curl 等) は通す
    origin = request.headers.get("origin")
    if (
        request.method not in _SAFE_METHODS
        and origin is not None
        and not _is_own_origin(origin, request)
    ):
        return JSONResponse(
            status_code=403, content={"detail": "cross-origin requests are not allowed"}
        )
    # max_body_size は body を読んだときに上限を超えたと分かるので、body を読まない endpoint (pair・clear 等) は、
    # 上限を超えた要求でも操作してしまう。操作の前に読み切り、超えていれば 413 にする (読んだ body は handler にも渡る)
    await request.body()
    return await call_next(request)


def _is_allowed_host(host: str | None) -> bool:
    """Host header のホスト名が、IP アドレス・localhost・ALLOWED_HOSTS のどれかか。

    request.url は読めない Host を接続を受けた address に置き換えるので、header を直に読む。
    """
    if host is None:
        return False
    try:
        authority = urlsplit(f"//{host}")
        hostname, _ = authority.hostname, authority.port
    except ValueError:
        # 閉じていない IPv6 の括弧、数字でない・範囲外の port など、読めない Host
        return False
    if hostname is None:
        return False
    if hostname == "localhost" or hostname in settings.allowed_hosts:
        return True
    try:
        ipaddress.ip_address(hostname)
    except ValueError:
        return False
    return True


def _is_own_origin(origin: str, request: Request) -> bool:
    """``origin`` が、要求を受けた API 自身の origin (URL の scheme と Host) か。"""
    try:
        scheme, netloc, *_ = urlsplit(origin.lower())
    except ValueError:
        # 閉じていない IPv6 の括弧など、URL として読めない Origin
        return False
    return (
        scheme == request.url.scheme
        and netloc == request.headers.get("host", "").lower()
    )


@app.exception_handler(RequestValidationError)
async def invalid_request(_: Request, exc: RequestValidationError) -> JSONResponse:
    # FastAPI の既定の handler は誤りに入力値を含めて返すので、64 KiB までの macro をそのまま返し、JSON の NaN・Infinity
    # (inf・nan として検査に届く) では応答を JSON にできずに 500 になる。入力値を除いた同じ形で返す
    errors = [
        {key: value for key, value in error.items() if key != "input"}
        for error in exc.errors()
    ]
    return JSONResponse(status_code=422, content={"detail": jsonable_encoder(errors)})


@app.exception_handler(NotConnectedError)
async def not_connected(_: Request, exc: NotConnectedError) -> JSONResponse:
    return JSONResponse(status_code=409, content={"detail": str(exc)})


@app.exception_handler(AdapterUnavailableError)
async def adapter_unavailable(_: Request, exc: AdapterUnavailableError) -> JSONResponse:
    return JSONResponse(status_code=503, content={"detail": str(exc)})


@app.exception_handler(InputBacklogError)
async def input_backlog(_: Request, exc: InputBacklogError) -> JSONResponse:
    return JSONResponse(
        status_code=429,
        content={"detail": str(exc)},
        headers={"Retry-After": str(math.ceil(exc.retry_after))},
    )
