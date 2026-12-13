#!/usr/bin/env bash
# API の project (api/) に web UI (web/) のビルド結果を置いたものと、api/uv.lock から書き出した requirements
# (deploy/install.sh に渡す一式のうち、REVISION を除くもの) を引数のディレクトリに作る。
# 本番 (mise run deploy) と CI (mise run check-runtime) が同じ一式を使うよう、両方がこれを使う。
set -euo pipefail

mkdir -p "$1"
dest="$(CDPATH='' cd -- "$1" && pwd)"
CDPATH='' cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.."

cp -R api/src api/pyproject.toml deploy "${dest}/"
# web UI は package の static/ に置き、API の wheel に含める。api/src/ に手元でビルドした古いファイルがあっても使わない
pnpm --dir web install --frozen-lockfile --silent
pnpm --dir web run build
static="${dest}/src/switch2_controller_api/static"
find "${static}" -mindepth 1 -delete
cp -R web/dist/. "${static}/"
# --emit-index-url: build-venv.sh の pip に、api/uv.lock を解決した index を伝える
uv export --quiet --locked --project api --no-dev --no-emit-project --emit-index-url --format requirements-txt --output-file "${dest}/requirements.txt"
uv export --quiet --locked --project api --only-group pip --no-emit-project --format requirements-txt --output-file "${dest}/pip-requirements.txt"
uv export --quiet --locked --project api --only-group build --no-emit-project --format requirements-txt --output-file "${dest}/build-constraints.txt"
