#!/usr/bin/env bash
# Debian 13 で root として実行し、uv export した requirements.txt と API の project から venv を作り直す。
# 本番 (deploy/install.sh) と CI (mise run check-runtime) が同じ手順で依存を入れるよう、両方がこれを使う。
set -euo pipefail

requirements="$1"
project="$2"
venv="$3"

# dbus-python と PyGObject は wheel が無く、venv の中で build する。PyGObject は実行時に GLib の typelib を読む。
DEBIAN_FRONTEND=noninteractive apt-get install -y -q --no-install-recommends \
  python3-venv python3-dev gcc pkg-config \
  libdbus-1-dev libglib2.0-dev libgirepository-2.0-dev libcairo2-dev gir1.2-glib-2.0

rm -rf "${venv}"
python3 -m venv "${venv}"
"${venv}/bin/pip" install --quiet --require-hashes -r "${requirements}"
"${venv}/bin/pip" install --quiet --no-deps "${project}"
