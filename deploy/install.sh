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
# 新しい venv は deploy ごとに別の場所に作り、確かめた後に .venv (symlink) を向け直す。作る途中で失敗しても、稼働中の
# venv は残る。venv は作った場所の path を console script の shebang 等に持つので、作った後に移さない
venv="${dest}/venvs/$(date -u +%Y%m%dT%H%M%SZ)"
# 切り替える前に失敗したら、使われない新しい venv を消す
trap 'rm -rf "${venv}"' EXIT
bash "${src}/deploy/build-venv.sh" "${src}" "${venv}"
# venv ごとに版を残し、.venv/REVISION が動いている版を示すようにする (手で前の venv に戻したときも食い違わない)
install -m 0644 "${src}/REVISION" "${venv}/REVISION"
# 動いている API を止める前に、新しい版を import でき (依存の欠け、nuxbt の版の確認)、今の設定を受け付けるかを、
# unit と同じ user と設定の file で確かめる
systemd-run --quiet --wait --pipe --collect \
  --property=User=switch2-controller --property=EnvironmentFile=-/etc/switch2-controller-api.env \
  "${venv}/bin/python" -I -c 'import switch2_controller_api.main'
# ここから接続先の unit と API を変える。手元の deploy が中断して出力を読む側がいなければ、この出力で SIGPIPE になって
# 終わり (EXIT の trap が新しい venv を消す)、何も変えない
echo "switching switch2-controller-api to ${venv##*/}" >&2

install -D -m 0644 "${src}/deploy/bluetooth-override.conf" /etc/systemd/system/bluetooth.service.d/switch2-controller-api.conf
install -m 0644 "${src}/deploy/switch2-controller-api.service" /etc/systemd/system/switch2-controller-api.service
systemctl daemon-reload
# 切り替えた後に失敗して終わるとき (EXIT の trap) に、unit の状態と journal と、最後に確かめた版へ戻す command を出す。
# .venv が指す新しい venv は消さず、次に確かめ終えた deploy が消す
report_failure() {
  local status=$?
  if ((status == 0)); then
    return
  fi
  echo "the deploy failed after switching switch2-controller-api to the new version; its status and log follow" >&2
  # API は bluetooth.service を Requires= に持つので、bluetoothd が起動しないと API も起動しない
  systemctl --no-pager status switch2-controller-api bluetooth >&2 || true
  journalctl --no-pager -u switch2-controller-api -n 50 >&2 || true
  # 確かめ終えた deploy はほかの venv を消すので、VERIFIED のある venv は通常 1 つ。venv の名前は作った時刻なので、
  # 複数あれば (消す途中で失敗した等) 最後のものが最後に確かめた版
  local verified=("${dest}"/venvs/*/VERIFIED)
  if [[ -e "${verified[-1]}" ]]; then
    local previous="${verified[-1]%/VERIFIED}"
    local revision
    revision="$(cat "${previous}/REVISION")"
    echo "to go back to the last verified version (${revision}), run:" >&2
    echo "  sudo ln -sfn ${previous} ${dest}/.venv && sudo systemctl restart switch2-controller-api" >&2
  fi
}
# API を止めた後は、確かめ終えるまで何も出力しない。手元の deploy が中断して ssh の出力を読む側がいなくなると、
# 次の出力で SIGPIPE になって終わり、API が止まったまま残るため
systemctl enable --quiet switch2-controller-api
# 動いている process が使う venv を、その下で消したり差し替えたりしないよう、API を止めてから向け直す
systemctl stop switch2-controller-api
# ここからの失敗 (bluetoothd を起動し直せない、API が起動しない等) は、どれも report_failure で報告する
trap report_failure EXIT
rm -rf "${dest}/.venv"
ln -s "${venv}" "${dest}/.venv"
# bluetoothd の restart で、WantedBy=bluetooth.service により API も起動する。起動できたかは後の start で確かめる
systemctl restart bluetooth

# -I: current directory の module を読まない
health_check=("${dest}/.venv/bin/python" -I -c 'import sys, urllib.request; urllib.request.urlopen(sys.argv[1], timeout=2)'
  http://127.0.0.1:8000/api/health)
# unit は Type=notify なので、起動の途中で終わる (設定の誤り等) と start が失敗する。起動した後も、要求に応え続け、
# 起動し直していないかを確かめる (nuxbt の process が起動の直後に終わると、API は watcher の確認 (1 秒ごと) で終了し、
# Restart=on-failure で RestartSec の後に起動し直す)
api_stays_up() {
  systemctl start switch2-controller-api || return
  for _ in {1..30}; do
    if "${health_check[@]}" 2>/dev/null; then
      sleep 5
      local restarts
      restarts="$(systemctl show --property NRestarts --value switch2-controller-api)"
      [[ "${restarts}" == 0 ]] && "${health_check[@]}" 2>/dev/null
      return
    fi
    sleep 1
  done
  return 1
}
api_stays_up
# 新しい venv で動き続けることを確かめてから、前に使っていた venv と、切り替えた後に失敗した venv を消す。
# 次の deploy が失敗したときの戻し先として、確かめたことを残す
touch "${venv}/VERIFIED"
find "${dest}/venvs" -mindepth 1 -maxdepth 1 ! -path "${venv}" -exec rm -rf {} +
