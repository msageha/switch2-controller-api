# Switch 2 Controller API

Linux の Bluetooth アダプタで Pro Controller を模し、Nintendo Switch 2 にボタンとスティックの入力を HTTP で送る API です。
API は Rust で書いた 1 つの実行ファイルで、Pro Controller の模倣 ([nuxbt](https://github.com/hannahbee91/nuxbt) の実装を移植したもの)、接続の管理、入力の受け付けを担います。
同じ port でブラウザ向けの画面 (web UI) も配信し、スマホやパソコンのブラウザから、Pro Controller と同じ配置のボタンとスティックで操作でき、ボタンの順番と長さを書いたマクロ (macro) も送れます。

```mermaid
flowchart LR
    browser([ブラウザ]) -- "web UI (/static/)" --> api[switch2-controller-api]
    browser -- "HTTP (REST)" --> api
    client([HTTP client]) -- "HTTP (REST)" --> api
    api -- "BlueZ (D-Bus)・kernel (L2CAP・MGMT)" --> adapter[Bluetooth アダプタ]
    adapter -- "Bluetooth Classic (HID)" --> switch[(Switch 2)]
```

> [!WARNING]
> 認証はありません。LAN 内の誰でも Switch 2 を操作できる前提で運用してください。ブラウザで開いた外部のサイトのページからの操作 (CSRF・DNS rebinding) は断ります (「デプロイ」)。Bluetooth では、アダプタは一度待ち受けると API を止めた後も見つけられる状態のまま残り、API が動いている間は電波の届く範囲の機器がペアリングできます (自動で承認します)。ペアリングの待ち受け (`mode` が `pairing`) には最初に接続した Switch が再接続の対象になるので、`/api/pair` の後は対象の Switch で操作を終えるか、`/api/disconnect` で待ち受けを止めます。

## 動かす環境

- x86_64 か arm64 (64-bit) の Debian 13 と、Bluetooth Classic (BR/EDR) に対応したアダプタ 1 つ。deploy は x86_64 と arm64 向けの実行ファイルだけを作るので、32-bit の ARM では動きません。BLE は使いません。アダプタが複数あると、API は BlueZ の path の順で最初のアダプタ (通常は `hci0`) を使います。ホストの起動や抜き差しで `hci` の番号が入れ替わると、ペアリングしたアダプタと食い違います。
- input plugin が HID の L2CAP の PSM を先に取らないよう、BlueZ の plugin をすべて外して bluetoothd を動かすので、ほかの Bluetooth 機器 (キーボード等) と同じホストでは使えません。専用の VM などで動かします。API は再接続の対象の link key を持っていれば、controller を作るたびに、kernel が持つアダプタの link key をその key だけに置き換えるので、BlueZ が key を保存したほかの機器は、bluetoothd が起動し直すまで認証できません (「接続」)。
- アダプタは USB で、device class が Bluetooth (class 0xE0・subclass 0x01・protocol 0x01) のものを使います。firmware が止まったアダプタを API が USB でリセットする (「接続」) のに、deploy の udev rule がこの class の機器の device node を service の group に許すためです。ほかの class のアダプタや USB でないアダプタでも動きますが、リセットはできず、待ち受けと再接続を止めずに、journal と `/api/status` の `error` に理由を残します。
- アダプタの firmware はホストに入れておきます。deploy は入れません。たとえば Realtek のアダプタは、Debian の `firmware-realtek` (apt の `non-free-firmware`) が要ります。
- LXC などネットワーク名前空間を分けたコンテナでは動きません。カーネルは Bluetooth のソケットをホストのネットワーク名前空間でしか作らせないためです。

## デプロイ

手元で `mise install` をしてから、ssh の接続先を `DEPLOY_HOST` に渡して実行します。deploy は API の実行ファイル (接続先の CPU 向けの、musl の静的な binary) と web UI を手元でビルドします。手元が Linux (Debian 等) なら、mise が入れる node が読む `libatomic1` と、Rust の build script を link する `gcc` を apt で入れておきます。ssh に tty を割り当てずに sudo を実行するので、接続先のユーザーはパスワードなしで sudo を使える必要があります。

```bash
DEPLOY_HOST=<user>@<host> mise run deploy
```

送るのは、git で追跡している file (未 commit の変更を含みます) からビルドした API の実行ファイルと web UI (`web/`) と、`deploy/` の file です。web UI は実行ファイルと同じ directory の `static/` に置きます。新しく作った file は `git add` してから実行します。送った revision (`git describe --always`、未 commit の変更があれば `-dirty` を付ける) と、送った中身の tree の hash (未 commit の変更の中身も見分けられる) は、接続先の `/opt/switch2-controller-api/current/REVISION` に残ります。

`deploy/install.sh` が接続先で次を行います。

1. BlueZ が入っていなければ apt で入れる (入っている BlueZ は更新しません。更新は bluetoothd を起動し直し、稼働中の API も止めるので、host の package の更新で行います)
2. 実行ファイルと web UI を `/opt/switch2-controller-api/releases/` の下の新しい directory に置く
3. 新しい版が動き、今の設定 (`/etc/switch2-controller-api.env`) を受け付けることを確かめる
4. bluetoothd を plugin なしで起動する drop-in (`deploy/bluetooth-override.conf` を `/etc/systemd/system/bluetooth.service.d/switch2-controller-api.conf` に置く) と、API の systemd unit (`deploy/switch2-controller-api.service`) と、Bluetooth の USB アダプタの udev rule (`deploy/bluetooth-adapter.rules` を `/etc/udev/rules.d/90-switch2-controller-api.rules` に置き、今つながっているアダプタにも当てる。API にアダプタのリセットを許し、USB の autosuspend を止める) を入れる
5. API を止めて `/opt/switch2-controller-api/current` (symlink) を新しい版に向け直し、起動する
6. API が `/api/health` に応え、5 秒後も起動し直さずに応えることを確かめてから、前の版を消す

API を止める (5) 前に失敗すると、稼働中の API はそのまま動き、新しい版は消します (4 の途中か後なら、4 で入れ終えたもの (udev rule・drop-in・unit) は新しい版のまま残ります)。止めた後に失敗すると (起動しない、bluetoothd を起動し直せない等)、unit の状態と journal を出し、前に確かめた版があれば、そこへ戻す command (`current` を向け直して restart する) も出します。前の版は `releases/` に残り、udev rule と drop-in と unit は新しい版のまま残ります。手元の deploy を中断しても、接続先の deploy は続くことがあります (続いている間は、次の deploy が lock で失敗します)。結果は接続先で、`/opt/switch2-controller-api/current/REVISION` (動いている版)、`current/VERIFIED` の有無 (確かめ終えた版にだけある)、`systemctl status switch2-controller-api` で確かめます。

API は `http://<host>:8000` で待ち受けます。ブラウザで `http://<host>:8000/` を開くと web UI (`/static/`) に移ります。Swagger UI は `/docs` です。

ブラウザで開いた外部のサイトのページから操作されないよう、次の要求を断ります。

- `Host` のホスト名が、IP アドレス・`localhost`・`ALLOWED_HOSTS` のどれでもない要求 (`400`)。名前 (`switch2.local` 等) で接続するなら、その名前を `ALLOWED_HOSTS` に書きます。
- `POST` で、`Origin` が API の URL と違う要求 (`403`)。curl など `Origin` を付けない client と、web UI・`/docs` の Swagger UI からの要求は通ります。
- body が 1 MiB を超える要求 (`413`)。

reverse proxy の後ろに置くときは、proxy に `Host` を変えずに渡させ (nginx なら `proxy_set_header Host $http_host;`)、その名前を `ALLOWED_HOSTS` に書きます。proxy が TLS を終える (ブラウザで https で開く) なら、proxy に `X-Forwarded-Proto` を付けさせます (nginx なら `proxy_set_header X-Forwarded-Proto $scheme;`)。API がこの header を使うのは、`FORWARDED_ALLOW_IPS` (既定は `127.0.0.1`) の address から届いた要求だけなので、proxy が別の host にあれば、その IP アドレスを `/etc/switch2-controller-api.env` の `FORWARDED_ALLOW_IPS` に書きます (「設定」)。この header を使えないと、API は要求を http と見なし、https の `Origin` を付けた `POST` を `403` で断ります。

再接続を見張る処理が想定外の失敗で止まるか、link key を受け取れなくなると、API は非 0 で終了し、見張る処理が応答しなくなると unit の watchdog に止められ、どちらも systemd が起動し直します。panic で止まったときは、止まった箇所として backtrace を journal に残します。

API は bluetoothd の起動 (bluez の更新による起動し直しを含む) でも起動するので、止めておくときは `sudo systemctl stop` ではなく `sudo systemctl disable --now switch2-controller-api` を使います。

### 設定

`/etc/switch2-controller-api.env` に環境変数で書き、`sudo systemctl restart switch2-controller-api` で反映します。値に誤りがあると API は起動せず、restart が失敗します。理由は `journalctl -u switch2-controller-api` に出ます。

| 変数                  | 既定値      | 説明                                                                                                                                                                                                                                                                              |
| --------------------- | ----------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `SWITCH_ADDRESS`      | (なし)      | 再接続の対象を残していないとき (最初の起動等) に対象にする Switch の Bluetooth アドレス (`AA:BB:CC:DD:EE:FF` のように、16 進 2 桁を `:` で区切って 6 つ並べる。大文字と小文字は問わない)。対象を残した後は、`/api/pair` と `/api/reconnect` で替え、この設定は使わない (「接続」) |
| `RETRY_INTERVAL`      | `60`        | Switch に接続できないときに controller を作り直す間隔 (秒、10 以上)。link key のある Switch へはこちらから再接続し (失敗が続くと、10 秒からこの値まで間隔を延ばす。延ばし方は「接続」)、無い Switch には待ち受けを作り直す (待ち受けている間は作り直さない)                       |
| `ALLOWED_HOSTS`       | (なし)      | IP アドレスと `localhost` のほかに受け付ける、API の URL のホスト名 (例: `switch2.local`)。カンマで区切り、ホスト名だけを書く (port・scheme・path は付けない)。名前の前後の空白は無視し、大文字と小文字と末尾の dot は区別しない。ここに無い名前で接続すると `400`                |
| `FORWARDED_ALLOW_IPS` | `127.0.0.1` | `X-Forwarded-Proto` を使う接続元 (TLS を終える reverse proxy) の IP アドレスか、範囲 (`192.0.2.0/24` 等)。カンマで区切る。`*` はすべての接続元 (「デプロイ」)                                                                                                                     |

## 使い方

### ペアリング

1. `POST /api/pair` を送る。
2. Switch 2 で「コントローラー」→「持ちかた/順番を変える」を開く。
3. `GET /api/status` の `state` が `connected` になったら、`POST /api/press` で `a` を 1 回だけ押し、画面が閉じるまで待つ。

最初に接続した Switch が再接続の対象 (`switch_address`) になります。ペアリングの途中で API が起動し直すと、前の対象を残して `mode` が `stopped` になるので、`/api/pair` を送り直します。

### 接続

| 操作                                                                                                                                                                                                                           | Endpoint               |
| ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ---------------------- |
| 接続状態 (`state`・保とうとする接続の `mode`・再接続の対象の `switch_address` など。各 field の意味は `/docs`)                                                                                                                 | `GET /api/status`      |
| 今の接続を切ってペアリングを待つ (`mode` は `pairing`)。最初に接続した Switch を再接続の対象にし、それまでは今の対象を残す                                                                                                     | `POST /api/pair`       |
| 再接続の対象の Switch へ接続し直す (`mode` は `reconnect`)。`switch_address` を渡すと、その Switch を対象にする (body は省略可)。link key の無い Switch には待ち受けを作り直す。接続中に link key の無い Switch へ送ると `409` | `POST /api/reconnect`  |
| 切断し、`/api/reconnect` か `/api/pair` を送るまで接続しない (`mode` は `stopped`)。再接続の対象は残す                                                                                                                         | `POST /api/disconnect` |

再接続の対象が替わるのは、ペアリングの待ち受けに最初に接続したときと、`/api/reconnect` で address を渡したときだけです。`mode` が `reconnect` の待ち受けに対象と別の Switch が接続すると、入力を受け付けずに (`state` は `connecting` のまま) その Switch を切り、対象を待ち続けます。別の本体へ切り替えるときは `/api/pair` を使います。`/api/reconnect` で address を渡して、BlueZ が key を保存した本体 (Switch 1 等) へ切り替えると、API がほかの本体の key を kernel に戻した後は、bluetoothd が起動し直すまで認証できません。

Switch 2 はペアリングで No Bonding を指定するので、kernel はペアリングで決まった link key を接続が切れると消し、BlueZ も保存しません。Switch 2 は key を覚えていて、こちらからの接続にも待ち受けへの接続にもその key で認証を求めるので、API はペアリングで決まった key を kernel から受け取って残し、controller を作るたびに kernel に戻します。前の接続が残っていれば、先に切ります (残ったまま接続し直すと、Switch は入力を受け付けません)。作った controller がこちらから接続するときは、接続が無いことを確かめてから 2 秒待ちます (こちらが接続を切った直後に接続すると、Switch は接続を切ります)。こちらから接続したときは、Switch が player 番号を決めるまで `state` は `reconnecting` で、入力は `409` で断ります。

対象と `mode` と、対象の link key は `/var/lib/switch2-controller-api/reconnect-target.json` に残し、API が起動し直しても (watchdog などによる自動の起動し直しを含む) 使います。link key があればその Switch を操作できるので、この file と directory は service の user だけが読めます。`/api/disconnect` で止めたこと (`stopped`) も続きます。対象を残していないとき (最初の起動等) は、`SWITCH_ADDRESS` の Switch を対象にします。この file を読めないと API は起動せず、journal にその path を出します。file を消すと、対象と `mode` と link key を忘れて起動します (`mode` は `reconnect`)。書き込めないとき (disk の不具合等) は journal に理由を出し、書けるまで書き直します。対象を替えると、前の対象の link key は file から消えます。アダプタを替えたときは、Switch が新しいアダプタを知らないので `/api/pair` で再ペアリングします。

接続が切れると、controller は切れた理由を journal に残して止まり (`state` は `disconnected`)、API がすぐに作り直します (その controller を作ってから 10 秒たつまでは待ちます)。作り直した後の動きは、再接続の対象の link key を API か BlueZ が持っているか (`/api/status` の `bluetooth.switch_bonded`) で変わります。

- 持っているとき (ペアリングした Switch): controller を作り直し、こちらから再接続を試します。アダプタによっては、こちらからの接続の多くを Switch が直後に切り、通るかどうかが時間帯で大きく変わるので、失敗した直後は 10 秒の間隔で試し直し、続けて失敗するたびに間隔を倍にして `RETRY_INTERVAL` 秒まで延ばします。ただし、Switch が接続を受けた後に切られた失敗では、Switch は起きていて続けて試すと通りうるので、間隔を延ばさずに 10 秒で試し直します。試行に失敗する (Switch が player 番号を決める前に接続を切る場合を含む) と待ち受け (`connecting`) に移り、そこから 10 秒は、本体からの接続を受けられるよう作り直しません。待ち受けに接続した本体が接続を終える前に切ったときも、待ち受けを作り直してから 10 秒は同じです。待ち受けに本体が接続し直したときは、入力を受け付けさせるために L と R を 1 回押します。間隔は、Switch に接続したときと `/api/reconnect` を送ったときに 10 秒から数え直します。
- 持っていないとき (ペアリングの前に `SWITCH_ADDRESS` や `/api/reconnect` で対象を決めた等): こちらからは接続せず、待ち受けを続けて本体からの再接続・再ペアリングを待ちます。こちらから接続しても認証できないためです。本体から接続してこなければ、「持ちかた/順番を変える」を開いて再ペアリングし、ペアリングの手順 3 と同じく `a` を 1 回押して画面を閉じます。

controller (Switch と HID で話す処理) が失敗で止まると `state` は `crashed` になり、理由を `error` と journal に残します。`mode` が `pairing` か、再接続の対象があれば、`RETRY_INTERVAL` 秒以内に controller を作り直します。

アダプタは、kernel にも bluetoothd にも誤りを出さないまま Switch と接続できなくなることがあり、API と bluetoothd を起動し直しても直りません (USB のリセットか抜き差しで、firmware を読み込み直すと直ります)。`mode` が `reconnect` なら、API は次のどちらかのときにアダプタを USB でリセットし、firmware を読み込み直させます (journal に `resetting the Bluetooth adapter` を残します)。リセットでも直らないときは、アダプタを抜き差しします。

- 再接続の対象と 10 分つながらないとき。スリープ中の Switch 2 ともつながらず、アダプタの不調と見分けられないので、長めに待ちます。
- こちらからの再接続で、Switch が接続を受けた後に切る失敗 (「メトリクス」の `dropped`) が 2 分続いたとき。Switch は起きていると分かるので、10 分を待ちません。Switch が接続を受けない失敗 (`not_accepted`) が 2 回続くと、スリープに入ったかもしれないので、次の `dropped` から数え直します。

リセットの後は、どちらの時間も 0 から数え直し、時間が来てリセットした方は、次に待つ時間を倍に延ばします (3 時間まで)。接続したとき、`/api/disconnect` や `/api/pair` の後に再接続を始めたとき、対象を替えたときは、どちらも延びる前の時間に戻し、0 から数え直します。10 分から延びた時間は、`/api/reconnect` を送ったときと、接続を受けなかった Switch が受けるようになったとき (スリープが明けた等) にも、そこから 10 分で数え直します。

リセットの後は、10 秒待ってから controller を作り直し、再接続を続けます。そのときアダプタが現れ直していなければ (driver が firmware を読み込み直せなかった等)、1 回だけリセットし直します (journal に `the Bluetooth adapter has not come back after the reset` を残します)。

Switch 2 がスリープ中は再接続できません。Switch 2 のスリープは、この API が模す Switch 1 世代の Pro Controller では解除できないので、本体の電源ボタンか Joy-Con 2・Switch 2 の Pro Controller で解除します。スリープが長いと再接続の試行の間隔は `RETRY_INTERVAL` 秒まで延びているので、解除した後に早くつなぐときは `/api/reconnect` を送ります。こちらから再接続するときは、「持ちかた/順番を変える」の画面を閉じておきます。

再ペアリングでも繋がらない (本体が以前の key で接続を繰り返し、`state` が `connecting` のまま) ときは、次の順に試します。

1. Switch 2 の電源を切って入れ直す (スリープでは足りない)。
2. Switch 2 の「設定」→「コントローラーと周辺機器」→「コントローラーとの通信を切る」の後、「持ちかた/順番を変える」から再ペアリングする。純正品を含め、登録済みのコントローラーはすべて解除される。
3. アダプタの Bluetooth アドレスを変え、新しいコントローラーとして再ペアリングする。変え方はアダプタによる (`btmgmt public-addr`、Broadcom の vendor command 等)。

### メトリクス

`GET /api/metrics` は、接続の状態と、再接続の試行・アダプタのリセット・失敗の回数を Prometheus の text format で返します。Prometheus に scrape させると、接続の不調 (時間帯で再接続が通りにくくなる、アダプタのリセットが要る等) の頻度と傾向を後から調べられます。bluetoothd には問い合わせないので、bluetoothd が応答しないときも待たずに返します。ほかの endpoint と同じく `Host` を検査するので、IP アドレスと `localhost` のほかの名前で scrape するなら、その名前を `ALLOWED_HOSTS` に書きます。

```yaml
# Prometheus の scrape の設定の例
scrape_configs:
  - job_name: switch2-controller
    scrape_interval: 1m
    metrics_path: /api/metrics
    static_configs:
      - targets: ["<host>:8000"]
```

| メトリクス                                            | 型      | 内容                                                                                                                            |
| ----------------------------------------------------- | ------- | ------------------------------------------------------------------------------------------------------------------------------- |
| `switch2_controller_state{state}`                     | gauge   | 接続の状態 (`/api/status` の `state`)。`state` の値ごとに series があり、今の状態だけが `1`                                     |
| `switch2_controller_mode{mode}`                       | gauge   | 保とうとする接続 (`/api/status` の `mode`)。`mode` の値ごとに series があり、今の `mode` だけが `1`                             |
| `switch2_controller_reconnect_attempts_total{result}` | counter | こちらから Switch へ再接続した試行の数。各試行を、下表の `result` のどれか 1 つに数える                                         |
| `switch2_controller_adapter_resets_total`             | counter | Switch とつながらないので、アダプタを USB でリセットしようとした数 (失敗しても数え、USB でない等でリセットできなければ数えない) |
| `switch2_controller_crashes_total`                    | counter | controller が失敗で止まった (`state` が `crashed` になった) 数                                                                  |
| `switch2_controller_adapter_unavailable_total`        | counter | API が接続を保つ処理で、アダプタを使えなかった (bluetoothd が応答しない、アダプタが無い等) 数                                   |

| `result`       | 試行の結果                                                                                                                  |
| -------------- | --------------------------------------------------------------------------------------------------------------------------- |
| `connected`    | Switch が player 番号を決めた (`state` が `connected` になった)                                                             |
| `dropped`      | Switch が接続を受けた後、player 番号を決める前に失敗した (間隔を延ばさずに試し直す)                                         |
| `not_accepted` | Switch が接続を受ける前に失敗した (Switch が断った・応答しない、アダプタから接続を始められない等。続くと試行の間隔を延ばす) |
| `timed_out`    | 90 秒以上たっても結果が出ないので、API が止めて試し直した                                                                   |
| `crashed`      | アダプタの設定に失敗した等で、controller が止まった (`switch2_controller_crashes_total` にも数える)                         |
| `stopped`      | 結果が出る前に、`/api/disconnect` 等の操作・アダプタのリセット・API の終了で止めた                                          |

試行の結果は journal にも `the attempt to reconnect to <address> ended: <result>` と残します。結果が出た後に待ち受けで接続や失敗をしても、試行の結果は変わりません。アダプタを使えなかったことは、試行とは別に `switch2_controller_adapter_unavailable_total` に数え、journal に `cannot connect to the Switch: <理由>` と残します (`/api/reconnect` 等の操作に `503` を返した分は数えません)。

回数は API が起動してから数えたもので、まだ数えていない `result` も `0` で返します。API が起動し直すと 0 に戻ります (Prometheus は counter の reset として扱うので、`increase` と `rate` はそのまま使えます)。つながっていた時間の割合は `avg_over_time(switch2_controller_state{state="connected"}[1d])` で見積もれます (scrape できた時点の割合なので、scrape の間に切れて戻った分と、API が止まっていた間は入りません)。Switch 2 のスリープ中は、`reconnecting` と `connecting` を繰り返す (link key の無い Switch なら `connecting` が続く) のが正常です。

### 入力

`/api/clear` を除く入力は、Switch に接続しているときだけ受け付け、未接続なら `409` を返します。`202` は入力の列に積んだことを示し、Switch に届いたかは示しません。接続が切れると、再接続の後に古い入力を流さないよう、積んであった入力を捨てます。

入力を作ったときの接続へだけ送るには、`/api/status` の `input_epoch` を入力の body に付けます。`input_epoch` は、接続が替わったとき (同じ Switch への再接続と API の起動し直しを含む) と、`/api/clear` で入力を止めたときに変わり、付けた値が今の値と違う入力は、積まずに `409` を返します。止める前に作った入力が後から届いても積まず、別の client が接続を替えた後の Switch にも送りません。省くと確かめません (`null` は `422` で断ります)。

`/api/clear` にも `input_epoch` を付けられます。付けた値が今の値と同じときだけ止め、違えば止めずに `409` を返します (`409` は、値を読んだ後に止められたか接続が替わったことを示し、その後の入力は止めていません)。止めたかが分からない失敗 (応答が届かない・proxy の `502`・`504`) の後は、同じ値で送り直します。前の要求が処理済みなら `409`、まだなら今回の要求で止まり、後から届いた前の要求は値が合わずに何もしません。

実行を待つ入力が 60 秒分を超えている間は、新しい入力を `429` で断り、受け付けられるようになるまでの見込みの秒数を `Retry-After` で返します。待つ秒数は、実行中と待っている入力の各行から見積もります。API は約 8.3 ms (120 Hz) の周期で入力を進めるので、各行は書いた秒数に 1〜2 周期を足した時間で数え、0 秒の行は 1 周期で数えます。今の見込みは `/api/status` の `pending_input_seconds` で分かります。1 つの macro は 60 秒より長くても受け付けます。すぐに次の入力を送るときは、`/api/clear` で待っている入力を捨てます。

```bash
curl -X POST http://<host>:8000/api/press -H 'Content-Type: application/json' -d '{"buttons": ["a"]}'
curl -X POST http://<host>:8000/api/stick -H 'Content-Type: application/json' -d '{"stick": "left", "x": 0, "y": 100, "duration": 0.5}'
curl -X POST http://<host>:8000/api/macro -H 'Content-Type: application/json' -d '{"macro": "LOOP 3\n  A 0.1s\n  0.2s"}'
curl -X POST http://<host>:8000/api/clear
```

| Endpoint          | Body                                                                                                                                                                                                                                                               |
| ----------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `POST /api/press` | `buttons` (同時に押すボタン)・`duration` (秒、既定 0.1)・`input_epoch` (省略可)                                                                                                                                                                                    |
| `POST /api/stick` | `stick` (`left` / `right`)・`x`・`y` (-100〜100、右・上が正)・`duration` (秒、既定 0.3)・`input_epoch` (省略可)                                                                                                                                                    |
| `POST /api/macro` | `macro` (書式は下記)・`input_epoch` (省略可)                                                                                                                                                                                                                       |
| `POST /api/clear` | `input_epoch` (省略可。body ごと省略できる)。実行中と待ち行列の入力を捨て、押している入力を離す (次の入力は 0.05 秒後から始まる。接続は保つ)。新しい `input_epoch` を返す。未接続なら何もせず、`input_epoch` を `null` で返す (`input_epoch` を付けていれば `409`) |

ボタン名は `a` `b` `x` `y` `l` `r` `zl` `zr` `plus` `minus` `home` `capture` `l3` `r3` `up` `down` `left` `right` です。

macro は、1 行に同時に入れる入力と、それを続ける秒数を書きます (例: `A B 0.1s`、`L_STICK@+100-050 0.5s`、待つだけなら `0.2s`)。

- 入力の名前は `A` `B` `X` `Y` `L` `R` `ZL` `ZR` `PLUS` `MINUS` `HOME` `CAPTURE` `L_STICK_PRESS` `R_STICK_PRESS` `DPAD_UP` `DPAD_DOWN` `DPAD_LEFT` `DPAD_RIGHT` です。スティックは `L_STICK@` / `R_STICK@` の後に x と y (右・上が正) を符号付きの 3 桁で書きます。1 行に同じボタンを重ねて書くと 1 回書いたのと同じで、同じスティックを重ねて書くと後に書いた値を使います。
- `LOOP <回数>` は続く行を回数 (0〜99999) だけ繰り返し、`HOLD <入力>` は続く行の間その入力を押し続けます (前後に、その入力だけを押す 0.05 秒の行が入ります)。同じスティックを `HOLD` と続く行の両方で指定すると、続く行の値を使います。続く行は `LOOP`・`HOLD` の行より深く字下げ (空白かタブ) し、同じ段の行は同じ字下げにします。入れ子は 16 段までです。
- 語は空白かタブで区切ります (いくつ続けてもかまいません)。行末の空白・タブと、空の行は無視します。`#` で始まる行 (前に字下げがあってもかまいません) はコメントとして無視します。改行は LF か CRLF に限り、コメント以外の行は、表示できる ASCII 文字とタブに限ります。
- 秒数は小数 3 桁・1 行 60 秒まで、スティックの値は ±100 までです。
- 最後の行で入力を押したままなら、続けて送った入力と 1 回の長押しにつながらないよう、0.05 秒離す行を足します。`LOOP` と `HOLD` を展開した後の行数は、足した行を含めて 1〜10,000 行です。

macro は 65,536 文字までです。合わない macro には、ほかの検証の誤りと同じ形の `422` を返し、理由 (行に原因があれば行番号) を `detail` の `msg` に入れます。

## 開発

[mise](https://mise.jdx.dev/) を使います。API サーバーの Rust のプロジェクト (`Cargo.toml`・`Cargo.lock`・`src/`・`tests/`) は `api/` の下にあり、Rust を扱う `mise run` のタスクは、どこから実行しても `api/` で動きます。Rust の toolchain は mise が `mise.toml` の版で入れます。web UI は `web/` の下の Astro と React のプロジェクト (pnpm) で、`*-web` のタスクは `web/` で動きます。

```bash
mise trust    # このディレクトリの mise.toml を信頼する (初回のみ)
mise install  # mise.lock で固定した版のツールを入れ、git hook (pre-commit / commit-msg) を登録する
```

main を checkout したままの `git commit` は hook が止めるので、作業はブランチで行います。commit 時の hook は整形 (dprint・rustfmt・Biome)・lint (clippy・web UI の型の astro check と Biome・shellcheck・arbitre・zizmor・typos)・staged の差分の secret スキャン (gitleaks)・commit message の検査 (commitlint、Conventional Commits) を行います。CI (`.github/workflows/`) は PR ごとに同じ hook を全ファイルに実行し、x86_64 と arm64 の Debian 13 の container で本番と同じ手順による build・テスト (`mise run check-runtime`)、全履歴の secret スキャン、PR タイトルの検査も行います。

テスト (`api/tests/`) は、API に HTTP の要求を送って確かめます (TCP で待ち受けるサーバーに送るものを含む)。Bluetooth の向こう側にあたる、bluetoothd との D-Bus の呼び出し、link key の受け取りと kernel への戻し・接続の切断に使う kernel の Bluetooth の管理 interface (MGMT)、Switch と HID で話す controller の session と、経過時間を測る時計は、`api/src/bluetooth.rs` の trait の境界で偽物に置き換えるので、Switch とアダプタは要りません。設定の検証は、環境変数を読む入口 (`api/tests/settings.rs`) から確かめます。macro の書式・入力の値の範囲・設定・`Host` と `Origin` の検査のように、どの入力でも成り立つと定めたものは、[proptest](https://proptest-rs.github.io/proptest/) で生成した入力で確かめます。失敗すると、最小にした入力をテストの出力に出すので、残す入力はテストの固定の例に書きます。実際の Bluetooth の操作 (`api/src/system/`: D-Bus の呼び出しと agent、MGMT の命令と event、L2CAP の接続と Pro Controller の report) は、テストを通らないので、実機で確かめます。API は Linux の Bluetooth の socket を使うので、手元の検査 (`mise run lint`) は手元の OS によらず Linux 向けに行い、テストは `mise run check-runtime` (CI と同じく Debian 13) で実行します。

web UI の開発サーバーは、deploy した host の API を `API_URL` に渡して起動します (API は Linux の Bluetooth を使うので、手元では動きません)。`http://127.0.0.1:4321/static/` を開くと、`/api` への要求はその API へ送られ、画面の操作は実際の Switch に届きます。

```bash
API_URL=http://<host>:8000 mise run dev-web
```

web UI は、API の型を `web/src/api/openapi.json` (API の OpenAPI) から作ります (`web/src/api/schema.d.ts`。`dev-web`・`lint-web` と build が作り直すので、git では追跡しません)。API は Linux 向けにしか build できず、手元 (macOS) では OpenAPI を書き出せないので、`openapi.json` は `mise run check-runtime` が書き出します。API の request・response を変えたら、`check-runtime` (Debian 13) を実行し、書き換えられた `openapi.json` を同じ commit に含めます (CI の verify job は、食い違っていれば失敗します)。

### 依存の更新

[Renovate](https://docs.renovatebot.com/) が [msageha/.github の preset](https://github.com/msageha/.github/blob/main/renovate-preset.json) (使う版は `.github/renovate.json` の `extends` で固定する) で、毎週日曜 9 時から月曜 9 時 (Asia/Tokyo) に更新の PR を作ります。版の更新は公開から 7 日たってから PR になります。

| 対象                                                          | 7 日の猶予をかける設定                                      |
| ------------------------------------------------------------- | ----------------------------------------------------------- |
| Renovate が作る版の更新の PR                                  | preset の `minimumReleaseAge`                               |
| cargo が解決する API の依存 (`api/Cargo.lock` の再解決を含む) | `.cargo/config.toml` の `[registry] global-min-publish-age` |
| `pnpm install` が解決する web UI の依存                       | `web/pnpm-workspace.yaml` の `minimumReleaseAge`            |
| 手元の `mise use` / `mise upgrade`                            | `mise.toml` の `minimum_release_age`                        |

次は 7 日を待たずに PR になります。脆弱性の alert による更新 (自動では merge しない)、msageha/.github の preset と reusable workflow の更新 (minor / patch は自動で merge する)、action の同じ tag のまま commit SHA だけが変わる更新 (digest) です。Docker の image の digest は、Docker Hub がその tag を最後に push した時刻から 7 日を待ちます。Docker Hub から時刻を取れなかったときは、待たずに PR になります。prek が hook 用に作る commitlint の環境は、npm の `min-release-age` で 7 日未満の版を拒みます。 API と web UI の依存は、cargo と `pnpm install` 自身が 7 日未満の版を拒むので、脆弱性の修正版が公開から 7 日未満なら、API の依存は `api/` で `CARGO_RESOLVER_INCOMPATIBLE_PUBLISH_AGE=allow cargo update -p <crate> --precise <版>` で `api/Cargo.lock` に入れ (cargo は lock に入った版を使い続けます)、web UI の依存はその版を `web/pnpm-workspace.yaml` の `minimumReleaseAgeExclude` に足して入れます。

minor / patch、`api/Cargo.lock` と `web/pnpm-lock.yaml` の再解決、CI の verify job が使う Debian の image の digest は、CI が通れば Renovate が自動で merge します。`mise.toml` の `[tools]` を手で変えたら、`mise lock` で `mise.lock` を追従させて同じ commit に含めます。

共通ファイルは [dope-corp/template](https://github.com/dope-corp/template) から取り込んでいます。`@claude` のメンションへの応答 (`claude.yaml`) と週次の差分レビュー (`claude-sweep.yaml`) は、リポジトリの secret `CLAUDE_CODE_OAUTH_TOKEN` (`claude setup-token` で発行する) を使います。

### タスク

`mise run <task>` で実行します。一覧は `mise.toml` の `[tasks]` から hook が生成します。

<!-- dprint-ignore-start -->
<!-- mise-tasks -->
## `check-runtime`

- **Usage:** `check-runtime`

本番と同じ手順 (deploy/stage.sh) で API の実行ファイルと web UI をビルドし、実行ファイルが既定の設定と web UI を読めることを確かめ、テスト (api/tests/) を実行する (CI の verify job と同じ)。web UI の型を作る web/src/api/openapi.json が API の schema と違えば、書き換えて失敗する (書き換えた file を commit する)。引数は cargo test に渡す (例: --test settings)。

Debian 13 で実行する。テストの build が使う gcc と libc6-dev、web UI をビルドする node が使う libatomic1 は、先に apt で入れておく (CI の verify job と同じ)。

## `deploy`

- **Usage:** `deploy`

DEPLOY_HOST (ssh の接続先) に API を入れて起動し直し、要求に応えるまで確かめる。

接続先は Debian 13 (x86_64 か aarch64) で、Bluetooth のアダプタを持ち、ssh のユーザーがパスワードなしで sudo を使えること。
送るのは、git で追跡している file (未 commit の変更を含む) から手元でビルドした API の実行ファイルと web UI と、deploy/ の file で、送った revision と中身の tree の hash を接続先の /opt/switch2-controller-api/current/REVISION に残す。

## `dev-web`

- **Usage:** `dev-web`

web UI の開発サーバーを http://127.0.0.1:4321/static/ で起動する。/api への要求は API_URL の API (例: http://192.0.2.10:8000) へ送る。

API は Linux の Bluetooth を使うので、手元では動かさず、deploy した host の API を http で直に指す (TLS を終える reverse proxy を指すと、API が Origin の scheme を https と比べて POST を 403 で断る)。

## `docs`

- **Usage:** `docs`

README.md のタスク一覧を mise.toml から生成し直す

## `format`

- **Usage:** `format`

API のコードを整形する (ファイルを書き換える)

## `format-web`

- **Usage:** `format-web`

web UI (web/) のファイルを整形し、import と CSS のプロパティを並べ替える (ファイルを書き換える)。引数にファイルを渡すと、それだけを整形する

## `lint`

- **Usage:** `lint`

API のコードを、ファイルを書き換えずに検査する (整形・lint)。

1 つの検査が失敗しても残りを実行し、最後に失敗を返す。

## `lint-web`

- **Usage:** `lint-web`

web UI (web/) を、ファイルを書き換えずに検査する (型・lint・整形)。

1 つの検査が失敗しても残りを実行し、最後に失敗を返す。

## `pre-commit`

- **Usage:** `pre-commit`

全ファイルに pre-commit の hook を実行する (CI の prek job と同じ検査)
<!-- /mise-tasks -->
<!-- dprint-ignore-end -->

## ライセンス

Copyright (C) 2026 Mizuki Sango (msageha)

[AGPL-3.0-only](LICENSE) で公開しています。配布するときは、著作権表示 (Web UI の権利の表示を含む) を残し、受け取る人にソースコードを同じライセンスで提供する必要があります。改変版をネットワーク越しに使わせるときも、使う人にソースコードを同じように提供する必要があります。

`api/src/system/` には、MIT License の [nuxbt](https://github.com/hannahbee91/nuxbt) から移植したコードが含まれます。その著作権表示と許諾の条件は [NUXBT-LICENSE](api/src/system/NUXBT-LICENSE) にあります。
