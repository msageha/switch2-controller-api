#!/usr/bin/env bash
# deploy/install.sh に渡す一式 (API の project と、uv.lock から書き出した requirements) を引数のディレクトリに作る。
# 本番 (mise run deploy) と CI (mise run check-runtime) が同じ一式を使うよう、両方がこれを使う。
set -euo pipefail

mkdir -p "$1"
dest="$(CDPATH='' cd -- "$1" && pwd)"
CDPATH='' cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.."

cp -R src deploy pyproject.toml README.md "${dest}/"
uv export --quiet --locked --no-dev --no-emit-project --format requirements-txt --output-file "${dest}/requirements.txt"
uv export --quiet --locked --only-group pip --no-emit-project --format requirements-txt --output-file "${dest}/pip-requirements.txt"
uv export --quiet --locked --only-group build --no-emit-project --format requirements-txt --output-file "${dest}/build-constraints.txt"
