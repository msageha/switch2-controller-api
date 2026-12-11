"""FastAPI アプリ。Controller の起動と停止と、controller の例外から HTTP status への変換を行う。"""

import logging
from collections.abc import AsyncGenerator
from contextlib import asynccontextmanager

from fastapi import FastAPI, Request
from fastapi.responses import JSONResponse

from switch2_controller_api.api import router
from switch2_controller_api.controller import (
    AdapterUnavailableError,
    Controller,
    InvalidMacroError,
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


@app.exception_handler(InvalidMacroError)
async def invalid_macro(_: Request, exc: InvalidMacroError) -> JSONResponse:
    return JSONResponse(status_code=422, content={"detail": str(exc)})


@app.exception_handler(NotConnectedError)
async def not_connected(_: Request, exc: NotConnectedError) -> JSONResponse:
    return JSONResponse(status_code=409, content={"detail": str(exc)})


@app.exception_handler(AdapterUnavailableError)
async def adapter_unavailable(_: Request, exc: AdapterUnavailableError) -> JSONResponse:
    return JSONResponse(status_code=503, content={"detail": str(exc)})
