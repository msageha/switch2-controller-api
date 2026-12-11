#!/usr/bin/env bash
# Debian 13 で root として実行し、deploy/stage.sh が作った一式から venv を作り直す。
# 本番 (deploy/install.sh) と CI (mise run check-runtime) が同じ手順で依存を入れるよう、両方がこれを使う。
set -euo pipefail

src="$1"
venv="$2"

# dbus-python と PyGObject は wheel が無く、venv の中で build する。PyGObject は実行時に GLib の typelib を読む。
DEBIAN_FRONTEND=noninteractive apt-get install -y -q --no-install-recommends \
  python3-venv python3-dev gcc pkg-config \
  libdbus-1-dev libglib2.0-dev libgirepository-2.0-dev libcairo2-dev gir1.2-glib-2.0

# pip の版は uv.lock で固定するので、新しい版の案内を出させない
export PIP_DISABLE_PIP_VERSION_CHECK=1
# pip は sdist から build した wheel を cache し、次からは build 依存を見ずに使い回すので、cache を使わせない。
# build の子プロセスの pip にも効くよう、option ではなく環境変数で渡す
export PIP_NO_CACHE_DIR=1

rm -rf "${venv}"
python3 -m venv "${venv}"
"${venv}/bin/pip" install --quiet --require-hashes -r "${src}/pip-requirements.txt"
# build 依存も uv.lock の版と hash に固定する。固定しないと pip は build のたびにその時点の最新を取得する
"${venv}/bin/pip" install --quiet --require-hashes --build-constraint "${src}/build-constraints.txt" -r "${src}/requirements.txt"
"${venv}/bin/pip" install --quiet --no-deps --build-constraint "${src}/build-constraints.txt" "${src}"
