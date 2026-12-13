"""web UI (リポジトリ直下の `web/`) のビルド結果の配信。deploy/stage.sh がビルドして static/ に置く。"""

import os
from collections.abc import MutableMapping
from pathlib import Path
from typing import Any, override

from fastapi import Response
from fastapi.staticfiles import StaticFiles

# Astro は、名前に内容の hash を含むファイルをこのディレクトリに置く。
_HASHED_DIR = "_astro"


class WebFiles(StaticFiles):
    """
    static/ の下のファイルを、キャッシュの有効期間と、埋め込みを禁じるヘッダを付けて返す。

    名前に内容の hash を含むファイルは中身が変わらないので、検証させずに 1 年使わせる。
    HTML などの hash を含まないファイルは、使うたびに検証させる。Cache-Control が無いと、
    ブラウザは Last-Modified からの経過時間で鮮度を推定して古い HTML を使い続け、
    deploy し直した後に、古い HTML が指す (ビルドで消えた) hash 付きのファイルを読めなくなる。
    """

    def __init__(self) -> None:
        super().__init__(directory=Path(__file__).parent / "static", html=True)

    @override
    def file_response(
        self,
        full_path: str | os.PathLike[str],
        stat_result: os.stat_result,
        scope: MutableMapping[str, Any],
        status_code: int = 200,
    ) -> Response:
        response = super().file_response(
            full_path, stat_result, scope, status_code=status_code
        )
        hashed = self.get_path(scope).startswith(_HASHED_DIR + os.sep)
        response.headers["Cache-Control"] = (
            "max-age=31536000, immutable" if hashed else "no-cache"
        )
        # 画面から Switch を操作できるので、別のサイトのページに埋め込ませない (clickjacking の防止)。
        # ページの <meta> の CSP では frame-ancestors を指定できないので、ヘッダで付ける。
        response.headers["Content-Security-Policy"] = "frame-ancestors 'none'"
        return response
