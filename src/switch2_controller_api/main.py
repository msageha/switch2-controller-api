"""FastAPI アプリ。Controller の起動と停止と、例外から HTTP の応答への変換を行う。"""

import logging
import math
from collections.abc import AsyncGenerator
from contextlib import asynccontextmanager

from fastapi import FastAPI, Request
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
)
app.include_router(router)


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
