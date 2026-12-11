#!/usr/bin/env bash
# Debian 13 のホストで root として実行し、API を /opt/switch2-controller-api に入れて systemd で起動する。
# 引数のディレクトリには、src・pyproject.toml・README.md・deploy と、uv export した requirements.txt を置く (mise run deploy が用意する)。
set -euo pipefail

src="$1"
dest=/opt/switch2-controller-api

DEBIAN_FRONTEND=noninteractive apt-get install -y -q --no-install-recommends bluez

id switch2-controller >/dev/null 2>&1 \
  || useradd --system --no-create-home --shell /usr/sbin/nologin switch2-controller

bash "${src}/deploy/build-venv.sh" "${src}/requirements.txt" "${src}" "${dest}/.venv"

install -D -m 0644 "${src}/deploy/bluetooth-override.conf" /etc/systemd/system/bluetooth.service.d/override.conf
install -m 0644 "${src}/deploy/switch2-controller-api.service" /etc/systemd/system/switch2-controller-api.service
systemctl daemon-reload
systemctl restart bluetooth
systemctl enable switch2-controller-api
systemctl restart switch2-controller-api
