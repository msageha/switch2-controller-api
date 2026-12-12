#!/usr/bin/env bash
# API の project と、uv.lock から書き出した requirements (deploy/install.sh に渡す一式のうち、REVISION を除くもの) を
# 引数のディレクトリに作る。
# 本番 (mise run deploy) と CI (mise run check-runtime) が同じ一式を使うよう、両方がこれを使う。
set -euo pipefail

mkdir -p "$1"
dest="$(CDPATH='' cd -- "$1" && pwd)"
CDPATH='' cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.."

cp -R src deploy pyproject.toml README.md "${dest}/"
# --emit-index-url: build-venv.sh の pip に、uv.lock を解決した index を伝える
uv export --quiet --locked --no-dev --no-emit-project --emit-index-url --format requirements-txt --output-file "${dest}/requirements.txt"
uv export --quiet --locked --only-group pip --no-emit-project --format requirements-txt --output-file "${dest}/pip-requirements.txt"
uv export --quiet --locked --only-group build --no-emit-project --format requirements-txt --output-file "${dest}/build-constraints.txt"
