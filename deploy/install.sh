#!/usr/bin/env bash
# Debian 13 のホストで root として実行し、API を /opt/switch2-controller-api に入れて systemd で起動する。
# 引数のディレクトリには、src・pyproject.toml・README.md・deploy と、uv export した requirements.txt を置く (mise run deploy が用意する)。
set -euo pipefail

src="$1"
dest=/opt/switch2-controller-api

# dbus-python と PyGObject は wheel が無く、venv の中で build する。PyGObject は実行時に GLib の typelib を読む。
DEBIAN_FRONTEND=noninteractive apt-get install -y -q --no-install-recommends \
  bluez python3-venv python3-dev gcc pkg-config \
  libdbus-1-dev libglib2.0-dev libgirepository-2.0-dev libcairo2-dev gir1.2-glib-2.0

id switch2-controller >/dev/null 2>&1 \
  || useradd --system --no-create-home --shell /usr/sbin/nologin switch2-controller

rm -rf "${dest}"
python3 -m venv "${dest}/.venv"
"${dest}/.venv/bin/pip" install --quiet --require-hashes -r "${src}/requirements.txt"
"${dest}/.venv/bin/pip" install --quiet --no-deps "${src}"

install -D -m 0644 "${src}/deploy/bluetooth-override.conf" /etc/systemd/system/bluetooth.service.d/override.conf
install -m 0644 "${src}/deploy/switch2-controller-api.service" /etc/systemd/system/switch2-controller-api.service
systemctl daemon-reload
systemctl restart bluetooth
systemctl enable switch2-controller-api
systemctl restart switch2-controller-api
