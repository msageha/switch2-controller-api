#!/usr/bin/env bash
# Debian 13 のホストで root として実行し、API を /opt/switch2-controller-api に入れて systemd で起動し、要求に応えるまで確かめる。
# 引数のディレクトリは、deploy/stage.sh が作った一式に、送った revision を書いた REVISION を足したもの (mise run deploy が用意する)。
set -euo pipefail
# 同時に動くと、互いの venv を消し、unit と venv を食い違わせるので、host の上で 1 つずつにする。ほかの user が lock を
# 持って deploy を止められないよう、root だけが書ける /run に、root だけが開ける file を置く
umask 077
exec 9>/run/switch2-controller-api-install.lock
if ! flock --nonblock 9; then
  echo "another deploy of switch2-controller-api is running on this host" >&2
  exit 1
fi
# 作る file を service user (所有者でも group でもない) が読めるよう、ホストの umask によらず 022 にする
umask 022

src="$1"
dest=/opt/switch2-controller-api

DEBIAN_FRONTEND=noninteractive apt-get update -q
DEBIAN_FRONTEND=noninteractive apt-get install -y -q --no-install-recommends bluez

id switch2-controller >/dev/null 2>&1 \
  || useradd --system --no-create-home --shell /usr/sbin/nologin switch2-controller

# service user が入れ、ほかの user が module を置けない mode にする (既にある directory の mode も直す)
install -d -m 0755 "${dest}"
# 新しい venv は deploy ごとに別の場所に作り、作れたときだけ .venv (symlink) を向け直す。作る途中で失敗しても、稼働中の
# venv は残る。venv は作った場所の path を console script の shebang 等に持つので、作った後に移さない
venv="${dest}/venvs/$(date -u +%Y%m%dT%H%M%SZ)"
bash "${src}/deploy/build-venv.sh" "${src}" "${venv}"
# 動いている API を止める前に、新しい版が今の設定を受け付けるかを、unit と同じ user と設定の file で確かめる
systemd-run --quiet --wait --pipe --collect \
  --property=User=switch2-controller --property=EnvironmentFile=-/etc/switch2-controller-api.env \
  "${venv}/bin/python" -I -c 'import switch2_controller_api.settings'

install -D -m 0644 "${src}/deploy/bluetooth-override.conf" /etc/systemd/system/bluetooth.service.d/switch2-controller-api.conf
install -m 0644 "${src}/deploy/switch2-controller-api.service" /etc/systemd/system/switch2-controller-api.service
install -m 0644 "${src}/REVISION" "${dest}/REVISION"
systemctl daemon-reload
# 動いている process が使う venv を、その下で消したり差し替えたりしないよう、API を止めてから向け直す
systemctl stop switch2-controller-api
rm -rf "${dest}/.venv"
ln -s "${venv}" "${dest}/.venv"
# bluetoothd の restart は、enable 済みのホストでは WantedBy=bluetooth.service により API も起動する。どちらの場合も、
# 起動できたかは後の start で確かめる
systemctl restart bluetooth
systemctl enable switch2-controller-api

# -I: current directory の module を読まない
health_check=("${dest}/.venv/bin/python" -I -c 'import sys, urllib.request; urllib.request.urlopen(sys.argv[1], timeout=2)'
  http://127.0.0.1:8000/api/health)
# unit は Type=notify なので、起動の途中で終わる (設定の誤り等) と start が失敗する。起動した後も、要求に応え続け、
# 起動し直していないかを確かめる (nuxbt の process が起動の直後に終わると、API は watcher の確認 (1 秒ごと) で終了し、
# Restart=on-failure で RestartSec の後に起動し直す)
if systemctl start switch2-controller-api; then
  for _ in {1..30}; do
    if "${health_check[@]}" 2>/dev/null; then
      sleep 5
      restarts="$(systemctl show --property NRestarts --value switch2-controller-api)"
      if [[ "${restarts}" == 0 ]] && "${health_check[@]}" 2>/dev/null; then
        # 新しい venv で動き続けることを確かめてから、前に使っていた venv と、作る途中で失敗した venv を消す。
        # 確かめられなければ、前の venv は戻せるよう残す
        find "${dest}/venvs" -mindepth 1 -maxdepth 1 ! -path "${venv}" -exec rm -rf {} +
        exit 0
      fi
      break
    fi
    sleep 1
  done
fi
echo "switch2-controller-api did not stay up after the deploy; its status and log follow" >&2
systemctl --no-pager status switch2-controller-api >&2 || true
journalctl --no-pager -u switch2-controller-api -n 50 >&2 || true
exit 1
