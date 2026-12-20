#!/usr/bin/env bash
# Debian 13 のホストで root として実行し、API を /opt/switch2-controller-api に入れて systemd で起動し、要求に応えるまで確かめる。
# 引数のディレクトリは、deploy/stage.sh が作った一式に、送った revision を書いた REVISION を足したもの (mise run deploy が用意する)。
set -euo pipefail
# 同時に動くと、互いの release を消し、unit と release を食い違わせるので、host の上で 1 つずつにする。ほかの user が lock を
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

# 入っている bluez は更新しない。更新で bluetoothd が起動し直すと、Requires= で稼働中の API も止まり、新しい版を確かめる前に
# 止めることになる (bluez の更新は host の package の更新に任せる)
# dpkg-query は package を知らなければ 1、dpkg の database を読めなければ 2 で終わる。後者で入れ直すと更新しうるので止める
query_status=0
bluez_status="$(dpkg-query --show --showformat='${db:Status-Status}' bluez 2>/dev/null)" || query_status=$?
if ((query_status > 1)); then
  echo "cannot read the status of the bluez package (dpkg-query exited with ${query_status})" >&2
  exit 1
fi
case "${bluez_status}" in
  installed) ;;
  "" | not-installed | config-files)
    DEBIAN_FRONTEND=noninteractive apt-get update -q
    DEBIAN_FRONTEND=noninteractive apt-get install -y -q --no-install-recommends --no-upgrade bluez
    ;;
  # 入れる途中 (half-configured・triggers-pending 等) の package を apt に渡すと、更新しうる
  *)
    echo "the bluez package is in the state ${bluez_status}; finish it (e.g. dpkg --configure -a) and deploy again" >&2
    exit 1
    ;;
esac

id switch2-controller >/dev/null 2>&1 \
  || useradd --system --no-create-home --shell /usr/sbin/nologin switch2-controller

# service user が入れ、ほかの user がファイルを置けない mode にする (既にある directory の mode も直す)
install -d -m 0755 "${dest}" "${dest}/releases"
# 新しい版は deploy ごとに別の場所に置き、確かめた後に current (symlink) を向け直す。置く途中で失敗しても、稼働中の版は残る
release="${dest}/releases/$(date -u +%Y%m%dT%H%M%SZ)"
# 同じ名前の版 (時計が戻った等) があれば、その版を書き換えず、下の trap で消さないよう、作る前に失敗させる
mkdir -m 0755 "${release}"
# 切り替える前に失敗したら、使われない新しい版を消す
trap 'rm -rf "${release}"' EXIT
install -m 0755 "${src}/switch2-controller-api" "${release}/"
install -m 0644 "${src}/NUXBT-LICENSE" "${release}/"
cp -R "${src}/static" "${release}/static"
# 手元の umask (077 等) で作った一式でも、service user が web UI を読めるようにする
chmod -R u=rwX,go=rX "${release}/static"
# 版ごとに revision を残し、current/REVISION が動いている版を示すようにする (手で前の版に戻したときも食い違わない)
install -m 0644 "${src}/REVISION" "${release}/REVISION"
# 動いている API を止める前に、新しい版が動き、今の設定を受け付けるかを、unit と同じ user と設定の file で確かめる
systemd-run --quiet --wait --pipe --collect \
  --property=User=switch2-controller --property=EnvironmentFile=-/etc/switch2-controller-api.env \
  "${release}/switch2-controller-api" check
# ここから接続先の unit と API を変える。手元の deploy が中断して出力を読む側がいなければ、この出力で SIGPIPE になって
# 終わり (EXIT の trap が新しい版を消す)、何も変えない
echo "switching switch2-controller-api to ${release##*/}" >&2

# udevadm の失敗で、unit だけを置き換えたまま止まらないよう、unit より先に入れる
install -m 0644 "${src}/deploy/bluetooth-adapter.rules" /etc/udev/rules.d/90-switch2-controller-api.rules
udevadm control --reload
# 今つながっているアダプタにも rule を当てる (次に抜き差しするまで待たない)
udevadm trigger --settle --action=change --subsystem-match=usb --attr-match=bDeviceClass=e0
install -D -m 0644 "${src}/deploy/bluetooth-override.conf" /etc/systemd/system/bluetooth.service.d/switch2-controller-api.conf
install -m 0644 "${src}/deploy/switch2-controller-api.service" /etc/systemd/system/switch2-controller-api.service
systemctl daemon-reload
# 切り替えた後に失敗して終わるとき (EXIT の trap) に、unit の状態と journal と、最後に確かめた版へ戻す command を出す。
# current が指す新しい版は消さず、次に確かめ終えた deploy が消す
report_failure() {
  local status=$?
  if ((status == 0)); then
    return
  fi
  echo "the deploy failed after switching switch2-controller-api to the new version; its status and log follow" >&2
  # API は bluetooth.service を Requires= に持つので、bluetoothd が起動しないと API も起動しない
  systemctl --no-pager status switch2-controller-api bluetooth >&2 || true
  journalctl --no-pager -u switch2-controller-api -n 50 >&2 || true
  # 確かめ終えた deploy はほかの版を消すので、VERIFIED のある版は通常 1 つ。版の名前は作った時刻なので、複数あれば
  # (消す途中で失敗した等) 最後のものが最後に確かめた版
  local verified=("${dest}"/releases/*/VERIFIED)
  if [[ -e "${verified[-1]}" ]]; then
    local previous="${verified[-1]%/VERIFIED}"
    local revision
    revision="$(cat "${previous}/REVISION")"
    echo "to go back to the last verified version (${revision}), run:" >&2
    echo "  sudo ln -sfn ${previous} ${dest}/current && sudo systemctl restart switch2-controller-api" >&2
  fi
}
# API を止めた後は、確かめ終えるまで何も出力しない。手元の deploy が中断して ssh の出力を読む側がいなくなると、
# 次の出力で SIGPIPE になって終わり、API が止まったまま残るため
systemctl enable --quiet switch2-controller-api
# 動いている process が使う版を、その下で差し替えないよう、API を止めてから向け直す
systemctl stop switch2-controller-api
# ここからの失敗 (bluetoothd を起動し直せない、API が起動しない等) は、どれも report_failure で報告する
trap report_failure EXIT
ln -sfn "${release}" "${dest}/current"
# bluetoothd の restart で、WantedBy=bluetooth.service により API も起動する。起動できたかは後の start で確かめる
systemctl restart bluetooth

# API の /api/health が 200 を返すか。Debian の最小構成に HTTP の client は無いので、bash の /dev/tcp で送る
health_check() {
  local status
  exec 3<>/dev/tcp/127.0.0.1/8000 || return
  printf 'GET /api/health HTTP/1.1\r\nHost: 127.0.0.1:8000\r\nConnection: close\r\n\r\n' >&3
  # 期限までに status line を読み切れないと、read は読んだ途中までを status に残すので、失敗を空の status にする
  read -r -t 2 _ status _ <&3 || status=
  exec 3<&-
  [[ "${status}" == 200 ]]
}
# unit は Type=notify なので、起動の途中で終わる (設定の誤り等) と start が失敗する。起動した後も、要求に応え続け、
# 起動し直していないかを確かめる (起動の直後に止まる失敗は、systemd が Restart=on-failure で RestartSec の後に起動し直す)
api_stays_up() {
  systemctl start switch2-controller-api || return
  for _ in {1..30}; do
    # 応えないことは失敗ではなく、待ち続ける理由なので、set -e で止めない
    # shellcheck disable=SC2310
    if health_check 2>/dev/null; then
      sleep 5
      local restarts
      restarts="$(systemctl show --property NRestarts --value switch2-controller-api)"
      # shellcheck disable=SC2310
      [[ "${restarts}" == 0 ]] && health_check 2>/dev/null
      return
    fi
    sleep 1
  done
  return 1
}
api_stays_up
# 新しい版で動き続けることを確かめてから、前に使っていた版と、切り替えた後に失敗した版を消す。
# 次の deploy が失敗したときの戻し先として、確かめたことを残す
touch "${release}/VERIFIED"
find "${dest}/releases" -mindepth 1 -maxdepth 1 ! -path "${release}" -exec rm -rf {} +
