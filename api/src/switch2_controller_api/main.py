"""FastAPI アプリ。Controller の起動と停止、web UI の配信、ブラウザ経由の要求と大きな body の拒否、例外から HTTP の応答への変換を行う。"""

import ipaddress
import logging
import math
from collections.abc import AsyncGenerator, Awaitable, Callable
from contextlib import asynccontextmanager
from urllib.parse import urlsplit

from fastapi import FastAPI, Request, Response
from fastapi.encoders import jsonable_encoder
from fastapi.exceptions import RequestValidationError
from fastapi.responses import JSONResponse, RedirectResponse

from switch2_controller_api import systemd
from switch2_controller_api.api import router
from switch2_controller_api.controller import Controller
from switch2_controller_api.errors import (
    AdapterUnavailableError,
    AlreadyConnectedError,
    InputBacklogError,
    NotConnectedError,
    StaleInputEpochError,
)
from switch2_controller_api.settings import settings
from switch2_controller_api.web import WebFiles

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
        switch_address=settings.switch_address,
        retry_interval=settings.retry_interval,
        state_directory=settings.state_directory,
    )
    controller.start()
    app.state.controller = controller
    # unit の Type=notify に起動を終えたことを伝える。uvicorn は lifespan の startup の後に listen するので、listen の
    # 直前になる (listen できたかは deploy/install.sh が HTTP で確かめる)
    systemd.notify("READY=1")
    try:
        yield
    finally:
        controller.close()


app = FastAPI(
    title="Switch 2 Controller API",
    description="Bluetooth で Pro Controller を模し、Nintendo Switch 2 に入力を送る API。",
    lifespan=lifespan,
    max_body_size=_MAX_BODY_SIZE,
    # この API は OpenTelemetry を使わない。FastAPI の組み込みの計測は、有効だと要求ごとに opentelemetry-api の trace・
    # metrics・logs を呼び、その版との組み合わせによって全要求が失敗しうるので切る。切っても FastAPI は要求ごとに
    # opentelemetry の context を読むので、版の組み合わせの不具合はテストが要求を送って見つける
    telemetry={"tracing": False, "metrics": False, "logs": False},
)
app.include_router(router)
app.mount("/static", WebFiles())


@app.get("/", include_in_schema=False)
async def index() -> RedirectResponse:
    return RedirectResponse("/static/")


@app.middleware("http")
async def reject_cross_site_and_oversized_requests(  # noqa: PLR0917 - Starlette の middleware の呼び出し規約
    request: Request, call_next: Callable[[Request], Awaitable[Response]]
) -> Response:
    # DNS rebinding では、ブラウザは攻撃者の名前を Host に入れ、攻撃者のページと同じ origin として API に送る。
    # IP アドレスは攻撃者の持つ名前になりえないので、名前は設定したものだけを受け付ける
    host_name = _host_name(request.headers.get("host", ""))
    if host_name is None:
        return JSONResponse(
            status_code=400,
            content={"detail": "the Host header is missing or unreadable"},
        )
    if not _is_allowed_host_name(host_name):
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
        and not _is_own_origin(origin, request=request)
    ):
        return JSONResponse(
            status_code=403, content={"detail": "cross-origin requests are not allowed"}
        )
    # max_body_size は body を読んだときに上限を超えたと分かるので、body を読まない endpoint (pair・clear 等) は、
    # 上限を超えた要求でも操作してしまう。操作の前に読み切り、超えていれば 413 にする (読んだ body は handler にも渡る)
    await request.body()
    return await call_next(request)


def _host_name(host: str) -> str | None:
    """
    Host header のホスト名 (小文字、末尾の dot を除く)。読めなければ None。

    request.url は読めない Host を接続を受けた address に置き換えるので、header を直に読む。
    """
    try:
        authority = urlsplit(f"//{host}")
        hostname, _ = authority.hostname, authority.port
    except ValueError:
        # 閉じていない IPv6 の括弧、数字でない・範囲外の port など
        return None
    # Host は host と port だけを書く (RFC 9110 7.2)。userinfo・path・query・fragment を含む値は読めない Host とする
    if authority.netloc != host or "@" in host:
        return None
    # 末尾の dot は、同じ名前を DNS の完全な名前 (FQDN) で書いたもの
    return (hostname or "").removesuffix(".") or None


def _is_allowed_host_name(name: str) -> bool:
    """ホスト名が、IP アドレス・localhost・ALLOWED_HOSTS のどれかか。"""
    if name == "localhost" or name in settings.allowed_hosts:
        return True
    try:
        ipaddress.ip_address(name)
    except ValueError:
        return False
    return True


def _is_own_origin(origin: str, *, request: Request) -> bool:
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
@app.exception_handler(AlreadyConnectedError)
@app.exception_handler(StaleInputEpochError)
async def connection_conflict(
    _: Request, exc: NotConnectedError | AlreadyConnectedError | StaleInputEpochError
) -> JSONResponse:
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
