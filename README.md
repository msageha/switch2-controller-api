# Switch 2 Controller API

Linux の Bluetooth アダプタで Pro Controller を模し、Nintendo Switch 2 にボタンとスティックの入力を HTTP で送る API です。
Pro Controller の模倣は [nuxbt](https://github.com/hannahbee91/nuxbt) が行い、この API は接続の管理と入力の受け付けを担います。
同じ port でブラウザ向けの画面 (web UI) も配信し、スマホやパソコンのブラウザから、Pro Controller と同じ配置のボタンとスティックで操作でき、ボタンの順番と長さを書いたマクロ (macro) も送れます。

```mermaid
flowchart LR
    browser([ブラウザ]) -- "web UI (/static/)" --> api[switch2-controller-api]
    browser -- "HTTP (REST)" --> api
    client([HTTP client]) -- "HTTP (REST)" --> api
    api -- "nuxbt / BlueZ" --> adapter[Bluetooth アダプタ]
    adapter -- "Bluetooth Classic (HID)" --> switch[(Switch 2)]
```

> [!WARNING]
> 認証はありません。LAN 内の誰でも Switch 2 を操作できる前提で運用してください。ブラウザで開いた外部のサイトのページからの操作 (CSRF・DNS rebinding) は断ります (「デプロイ」)。Bluetooth では、アダプタは一度待ち受けると API を止めた後も見つけられる状態のまま残り、API が動いている間は電波の届く範囲の機器がペアリングできます (自動で承認します)。ペアリングの待ち受け (`mode` が `pairing`) には最初に接続した Switch が再接続の対象になるので、`/api/pair` の後は対象の Switch で操作を終えるか、`/api/disconnect` で待ち受けを止めます。

## 動かす環境

- x86_64 か arm64 (64-bit) の Debian 13 と、Bluetooth Classic (BR/EDR) に対応したアダプタ 1 つ。32-bit の ARM では、nuxbt の依存 (PyQt6) に入れられる wheel が無いので動きません。BLE は使いません。アダプタが複数あると、API は BlueZ の path の順で最初のアダプタ (通常は `hci0`) を使います。ホストの起動や抜き差しで `hci` の番号が入れ替わると、ペアリングしたアダプタと食い違います。
- input plugin が HID の L2CAP の PSM を先に取らないよう、BlueZ の plugin をすべて外して bluetoothd を動かすので、ほかの Bluetooth 機器 (キーボード等) と同じホストでは使えません。専用の VM などで動かします。API は再接続の対象の link key を持っていれば、controller を作るたびに、kernel が持つアダプタの link key をその key だけに置き換えるので、BlueZ が key を保存したほかの機器は、bluetoothd が起動し直すまで認証できません (「接続」)。
- アダプタの firmware はホストに入れておきます。deploy は入れません。たとえば Realtek のアダプタは、Debian の `firmware-realtek` (apt の `non-free-firmware`) が要ります。
- LXC などネットワーク名前空間を分けたコンテナでは動きません。カーネルは Bluetooth のソケットをホストのネットワーク名前空間でしか作らせないためです。

## デプロイ

手元で `mise install` をしてから、ssh の接続先を `DEPLOY_HOST` に渡して実行します。deploy は web UI を手元でビルドするので、手元が Linux (Debian 等) なら、mise が入れる node が読む `libatomic1` を apt で入れておきます。ssh に tty を割り当てずに sudo を実行するので、接続先のユーザーはパスワードなしで sudo を使える必要があります。

```bash
DEPLOY_HOST=<user>@<host> mise run deploy
```

送るのは git で追跡している file (未 commit の変更を含みます) と、それから手元でビルドした web UI (`web/`) です。web UI は API の package の `static/` に置き、API と一緒に入ります。新しく作った file は `git add` してから実行します。送った revision (`git describe --always`、未 commit の変更があれば `-dirty` を付ける) と、送った中身の tree の hash (未 commit の変更の中身も見分けられる) は、接続先の `/opt/switch2-controller-api/.venv/REVISION` に残ります。

`deploy/install.sh` が接続先で次を行います。

1. BlueZ と、依存の build に要るパッケージを apt で入れる
2. `api/uv.lock` で固定した依存の venv を `/opt/switch2-controller-api/venvs/` の下に新しく作る。依存は `api/pyproject.toml` の index (`https://pypi.flatt.tech/simple/`) から取得する
3. 新しい版を import でき、今の設定 (`/etc/switch2-controller-api.env`) を受け付けることを確かめる
4. bluetoothd を plugin なしで起動する drop-in (`deploy/bluetooth-override.conf` を `/etc/systemd/system/bluetooth.service.d/switch2-controller-api.conf` に置く) と、API の systemd unit (`deploy/switch2-controller-api.service`) を入れる
5. API を止めて `/opt/switch2-controller-api/.venv` (symlink) を新しい venv に向け直し、起動する
6. API が `/api/health` に応え、5 秒後も起動し直さずに応えることを確かめてから、前の venv を消す

API を止める (5) 前に失敗すると、稼働中の API はそのまま動き、新しい venv は消します (4 の後なら、drop-in と unit は新しい版になります)。止めた後に失敗すると (起動しない、bluetoothd を起動し直せない等)、unit の状態と journal を出し、前に確かめた版があれば、そこへ戻す command (`.venv` を向け直して restart する) も出します。前の venv は `venvs/` に残り、drop-in と unit は新しい版のまま残ります。手元の deploy を中断しても、接続先の deploy は続くことがあります (続いている間は、次の deploy が lock で失敗します)。結果は接続先で、`/opt/switch2-controller-api/.venv/REVISION` (動いている版)、`.venv/VERIFIED` の有無 (確かめ終えた版にだけある)、`systemctl status switch2-controller-api` で確かめます。

API は `http://<host>:8000` で待ち受けます。ブラウザで `http://<host>:8000/` を開くと web UI (`/static/`) に移ります。Swagger UI は `/docs` です。

ブラウザで開いた外部のサイトのページから操作されないよう、次の要求を断ります。

- `Host` のホスト名が、IP アドレス・`localhost`・`ALLOWED_HOSTS` のどれでもない要求 (`400`)。名前 (`switch2.local` 等) で接続するなら、その名前を `ALLOWED_HOSTS` に書きます。
- `POST` で、`Origin` が API の URL と違う要求 (`403`)。curl など `Origin` を付けない client と、web UI・`/docs` の Swagger UI からの要求は通ります。
- body が 1 MiB を超える要求 (`413`)。

reverse proxy の後ろに置くときは、proxy に `Host` を変えずに渡させ (nginx なら `proxy_set_header Host $http_host;`)、その名前を `ALLOWED_HOSTS` に書きます。proxy が TLS を終える (ブラウザで https で開く) なら、proxy に `X-Forwarded-Proto` を付けさせます (nginx なら `proxy_set_header X-Forwarded-Proto $scheme;`)。API がこの header を使うのは、uvicorn の `FORWARDED_ALLOW_IPS` (既定は `127.0.0.1`) の address から届いた要求だけなので、proxy が別の host にあれば、その IP アドレスを `/etc/switch2-controller-api.env` の `FORWARDED_ALLOW_IPS` に書きます。この header を使えないと、API は要求を http と見なし、https の `Origin` を付けた `POST` を `403` で断ります。

nuxbt の常駐プロセス (controller を管理する process、ペアリングを承認する agent、process の間で状態を共有する Manager) が終わるか、再接続を見張る処理が止まると、API は非 0 で終了するか unit の watchdog に止められ、systemd が起動し直します。watchdog に止められたときは、止まった箇所として全 thread の traceback を journal に残します。

API は bluetoothd の起動 (bluez の更新による起動し直しを含む) でも起動するので、止めておくときは `sudo systemctl stop` ではなく `sudo systemctl disable --now switch2-controller-api` を使います。

### 設定

`/etc/switch2-controller-api.env` に環境変数で書き、`sudo systemctl restart switch2-controller-api` で反映します。値に誤りがあると API は起動せず、restart が失敗します。理由は `journalctl -u switch2-controller-api` に出ます。

| 変数             | 既定値 | 説明                                                                                                                                                                                                                                                                              |
| ---------------- | ------ | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `SWITCH_ADDRESS` | (なし) | 再接続の対象を残していないとき (最初の起動等) に対象にする Switch の Bluetooth アドレス (`AA:BB:CC:DD:EE:FF` のように、16 進 2 桁を `:` で区切って 6 つ並べる。大文字と小文字は問わない)。対象を残した後は、`/api/pair` と `/api/reconnect` で替え、この設定は使わない (「接続」) |
| `RETRY_INTERVAL` | `60`   | Switch に接続できないときに controller を作り直す間隔 (秒、10 以上)。link key のある Switch へはこちらから再接続し (失敗した直後は 10 秒の間隔から始め、続けて失敗するたびに倍にしてこの値まで延ばす)、無い Switch には待ち受けを作り直す (待ち受けている間は作り直さない)        |
| `ALLOWED_HOSTS`  | (なし) | IP アドレスと `localhost` のほかに受け付ける、API の URL のホスト名 (例: `switch2.local`)。カンマで区切り、ホスト名だけを書く (port・scheme・path は付けない)。名前の前後の空白は無視し、大文字と小文字と末尾の dot は区別しない。ここに無い名前で接続すると `400`                |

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

接続が切れると、nuxbt が同じ Switch へ 2 回まで再接続を試し (`state` は `reconnecting`)、失敗すると待ち受け (`connecting`) に移ります。その後の動きは、再接続の対象の link key を API か BlueZ が持っているか (`/api/status` の `bluetooth.switch_bonded`) で変わります。

- 持っているとき (ペアリングした Switch): controller を作り直し、こちらから再接続を試します。アダプタによっては、こちらからの接続の多くを Switch が直後に切り、通るかどうかが時間帯で大きく変わるので、失敗した直後は 10 秒の間隔で試し直し、続けて失敗するたびに間隔を倍にして `RETRY_INTERVAL` 秒まで延ばします。試行に失敗して待ち受けに移ってから 10 秒は、本体からの接続を受けられるよう作り直しません。間隔は、Switch に接続したときと `/api/reconnect` を送ったときに 10 秒から数え直します。
- 持っていないとき (ペアリングの前に `SWITCH_ADDRESS` や `/api/reconnect` で対象を決めた等): こちらからは接続せず、待ち受けを続けて本体からの再接続・再ペアリングを待ちます。こちらから接続しても認証できないためです。本体から接続してこなければ、「持ちかた/順番を変える」を開いて再ペアリングし、ペアリングの手順 3 と同じく `a` を 1 回押して画面を閉じます。

controller の process が落ちると `state` は `crashed` になり、理由を `error` に残します。例外で終わったときは、例外の型と message を `error` に、traceback を journal に残します。`mode` が `pairing` か、再接続の対象があれば、`RETRY_INTERVAL` 秒以内に controller を作り直します。

Switch 2 がスリープ中は再接続できません。Switch 2 のスリープは、この API が模す Switch 1 世代の Pro Controller では解除できないので、本体の電源ボタンか Joy-Con 2・Switch 2 の Pro Controller で解除します。スリープが長いと再接続の試行の間隔は `RETRY_INTERVAL` 秒まで延びているので、解除した後に早くつなぐときは `/api/reconnect` を送ります。こちらから再接続するときは、「持ちかた/順番を変える」の画面を閉じておきます。

再ペアリングでも繋がらない (本体が以前の key で接続を繰り返し、`state` が `connecting` のまま) ときは、次の順に試します。

1. Switch 2 の電源を切って入れ直す (スリープでは足りない)。
2. Switch 2 の「設定」→「コントローラーと周辺機器」→「コントローラーとの通信を切る」の後、「持ちかた/順番を変える」から再ペアリングする。純正品を含め、登録済みのコントローラーはすべて解除される。
3. アダプタの Bluetooth アドレスを変え、新しいコントローラーとして再ペアリングする。変え方はアダプタによる (`btmgmt public-addr`、Broadcom の vendor command 等)。

### 入力

`/api/clear` を除く入力は、Switch に接続しているときだけ受け付け、未接続なら `409` を返します。`202` は入力の列に積んだことを示し、Switch に届いたかは示しません。接続が切れると、再接続の後に古い入力を流さないよう、積んであった入力を捨てます。

入力を作ったときの接続へだけ送るには、`/api/status` の `input_epoch` を入力の body に付けます。`input_epoch` は、接続が替わったとき (同じ Switch への再接続と API の起動し直しを含む) と、`/api/clear` で入力を止めたときに変わり、付けた値が今の値と違う入力は、積まずに `409` を返します。止める前に作った入力が後から届いても積まず、別の client が接続を替えた後の Switch にも送りません。省くと確かめません (`null` は `422` で断ります)。

`/api/clear` にも `input_epoch` を付けられます。付けた値が今の値と同じときだけ止め、違えば止めずに `409` を返します (`409` は、値を読んだ後に止められたか接続が替わったことを示し、その後の入力は止めていません)。止めたかが分からない失敗 (応答が届かない・proxy の `502`・`504`) の後は、同じ値で送り直します。前の要求が処理済みなら `409`、まだなら今回の要求で止まり、後から届いた前の要求は値が合わずに何もしません。

実行を待つ入力が 60 秒分を超えている間は、新しい入力を `429` で断り、受け付けられるようになるまでの見込みの秒数を `Retry-After` で返します。待つ秒数は、実行中と待っている入力の各行から見積もります。nuxbt は約 7.6 ms の周期で入力を進めるので、各行は書いた秒数に 1〜2 周期を足した時間で数え、0 秒の行は 1 周期で数えます。今の見込みは `/api/status` の `pending_input_seconds` で分かります。1 つの macro は 60 秒より長くても受け付けます。すぐに次の入力を送るときは、`/api/clear` で待っている入力を捨てます。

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

[mise](https://mise.jdx.dev/) を使います。API サーバーの Python のプロジェクト (`pyproject.toml`・`uv.lock`・`.python-version`・`src/`・`tests/`) は `api/` の下にあり、Python を扱う `mise run` のタスクは、どこから実行しても `api/` で動きます。web UI は `web/` の下の Astro と React のプロジェクト (pnpm) で、`*-web` のタスクは `web/` で動きます。

```bash
mise trust    # このディレクトリの mise.toml を信頼する (初回のみ)
mise install  # mise.lock で固定した版のツールを入れ、git hook (pre-commit / commit-msg) を登録する
```

main を checkout したままの `git commit` は hook が止めるので、作業はブランチで行います。commit 時の hook は整形 (dprint・ruff・Biome)・lint (ruff・モジュール間の依存の import-linter・型の ty・web UI の型の astro check と Biome・shellcheck・jactionlint・zizmor・typos)・staged の差分の secret スキャン (gitleaks)・commit message の検査 (commitlint、Conventional Commits) を行います。CI (`.github/workflows/`) は PR ごとに同じ hook を全ファイルに実行し、x86_64 と arm64 の Debian 13 の container で本番と同じ手順による依存の build・import・テスト (`mise run check-runtime`)、全履歴の secret スキャン、PR タイトルの検査も行います。

テスト (`api/tests/`) は、API に HTTP の要求を送って確かめます (uvicorn の `Server` で起動するものを含む)。Bluetooth の向こう側にあたる、nuxbt が起動する process (controller を管理する process、ペアリングを承認する agent、状態を共有する Manager、controller ごとの process) と、bluetoothd との D-Bus の接続 (`dbus.SystemBus`)、link key の受け取りと kernel への戻し・接続の切断に使う kernel の Bluetooth の管理 interface (MGMT) は偽物に置き換えるので、Switch とアダプタは要りません。HTTP から作れない controller の process の失敗と、設定の検証は、それぞれの入口 (`api/tests/test_controller_process.py`・`api/tests/test_settings.py`) から確かめます。macro の書式・入力の値の範囲・設定・`Host` と `Origin` の検査のように、どの入力でも成り立つと定めたものは、[Hypothesis](https://hypothesis.readthedocs.io/) で生成した入力で確かめます。失敗すると、その入力を再現する `@reproduce_failure(...)` をテストの出力に出すので、テスト関数に付けて実行し直します。unit の起動コマンド (uvicorn の CLI) と、nuxbt の process の起動・agent の BlueZ への登録 (D-Bus と GLib の main loop) は、テストを通らず、deploy の最後の確認で確かめます。MGMT の命令と event は、テストも deploy の確認も通らないので、実機で確かめます。nuxbt が依存する dbus-python と PyGObject は Linux でしか build できないので、手元の検査 (`mise run lint`) はそれらと、同じく native library の要る pycairo・evdev を除いた依存で行い (dbus と gi の型は検査しません)、テストは `mise run check-runtime` (CI と同じく Debian 13 で root) で実行します。

web UI の開発サーバーは、deploy した host の API を `API_URL` に渡して起動します (API は Linux の Bluetooth を使うので、手元では動きません)。`http://127.0.0.1:4321/static/` を開くと、`/api` への要求はその API へ送られ、画面の操作は実際の Switch に届きます。

```bash
API_URL=http://<host>:8000 mise run dev-web
```

web UI は、API の型を `web/src/api/openapi.json` (API の OpenAPI) から作ります (`web/src/api/schema.d.ts`。`dev-web`・`lint-web` と build が作り直すので、git では追跡しません)。API は import の時点で D-Bus の library を要り、手元では OpenAPI を書き出せないので、`openapi.json` は `mise run check-runtime` が書き出します。API の request・response を変えたら、`check-runtime` (Debian 13) を実行し、書き換えられた `openapi.json` を同じ commit に含めます (CI の verify job は、食い違っていれば失敗します)。

### 依存の更新

[Renovate](https://docs.renovatebot.com/) が [dope-corp/.github の preset](https://github.com/dope-corp/.github/blob/main/renovate-preset.json) (使う版は `.github/renovate.json` の `extends` で固定する) で、毎週月曜 9 時前 (Asia/Tokyo) に更新の PR を作ります。版の更新は公開から 7 日たってから PR になります。

| 対象                                           | 7 日の猶予をかける設定                            |
| ---------------------------------------------- | ------------------------------------------------- |
| Renovate が作る版の更新の PR                   | preset の `minimumReleaseAge`                     |
| `api/uv.lock` の再解決 (`lockFileMaintenance`) | `api/pyproject.toml` の `[tool.uv] exclude-newer` |
| `pnpm install` が解決する web UI の依存        | `web/pnpm-workspace.yaml` の `minimumReleaseAge`  |
| 手元の `mise use` / `mise upgrade`             | `mise.toml` の `minimum_release_age`              |

次は 7 日を待たずに PR になります。脆弱性の alert による更新 (自動では merge しない)、dope-corp/.github の preset と reusable workflow の更新 (minor / patch は自動で merge する)、action の同じ tag のまま commit SHA だけが変わる更新 (digest) です。Docker の image の digest は、Docker Hub がその tag を最後に push した時刻から 7 日を待ちます。prek が hook 用に作る隔離環境 (commitlint 等) の推移的な依存にも猶予はかかりません。ただし web UI の依存は、`pnpm install` 自身が `web/pnpm-workspace.yaml` の `minimumReleaseAge` で 7 日未満の版を拒むので、脆弱性の修正版が公開から 7 日未満なら、その版を同じファイルの `minimumReleaseAgeExclude` に足して入れます。

minor / patch、`api/uv.lock` と `web/pnpm-lock.yaml` の再解決、CI の verify job が使う Debian の image の digest は、CI が通れば Renovate が自動で merge します。nuxbt は `nuxbt_patches.py` が内部を差し替えるので版を固定し、更新の PR は自動で merge しません。差し替えが今も効くかを実機で確かめ (テストは、controller の process で動く差し替えの多くを通りません)、`api/src/switch2_controller_api/nuxbt_patches.py` の `_PATCHED_NUXBT_VERSION` を同じ PR で新しい版に変えてから、手で merge します (変えないと import で止まり、CI の verify job が落ちます)。`api/.python-version` の Python の minor は、nuxbt 等の対応を確かめてから手で上げます。`mise.toml` の `[tools]` を手で変えたら、`mise lock` で `mise.lock` を追従させて同じ commit に含めます。

共通ファイルは [dope-corp/template](https://github.com/dope-corp/template) から取り込んでいます。`mise run template-diff` で template の main との差分を表示します。

### タスク

`mise run <task>` で実行します。一覧は `mise.toml` の `[tasks]` から hook が生成します。

<!-- dprint-ignore-start -->
<!-- mise-tasks -->
## `check-runtime`

- **Usage:** `check-runtime`

本番と同じ手順 (deploy/stage.sh と deploy/build-venv.sh) で web UI をビルドして依存を入れ、API のモジュールと web UI のファイルが入ったことを確かめ、テスト (api/tests/) を実行する (CI の verify job と同じ)。web UI の型を作る web/src/api/openapi.json が API の schema と違えば、書き換えて失敗する (書き換えた file を commit する)。引数は pytest に渡す。pytest は api/ で動くので、引数のパスは api/ からの相対パスで書く (例: tests/test_settings.py)。

Debian 13 で root として実行する (apt で build 用のパッケージを入れる)。web UI をビルドする node が使う libatomic1 は、先に apt で入れておく (CI の verify job と同じ)。

## `deploy`

- **Usage:** `deploy`

DEPLOY_HOST (ssh の接続先) に API を入れて起動し直し、要求に応えるまで確かめる。

接続先は Debian 13 で、Bluetooth のアダプタを持ち、ssh のユーザーがパスワードなしで sudo を使えること。
送るのは git で追跡している file (未 commit の変更を含む) と、それから手元でビルドした web UI で、送った revision と中身の tree の hash を接続先の /opt/switch2-controller-api/.venv/REVISION に残す。

## `dev-web`

- **Usage:** `dev-web`

web UI の開発サーバーを http://127.0.0.1:4321/static/ で起動する。/api への要求は API_URL の API (例: http://192.0.2.10:8000) へ送る。

API は Linux の Bluetooth を使うので、手元では動かさず、deploy した host の API を http で直に指す (TLS を終える reverse proxy を指すと、API が Origin の scheme を https と比べて POST を 403 で断る)。

## `docs`

- **Usage:** `docs`

README.md のタスク一覧を mise.toml から生成し直す

## `format`

- **Usage:** `format`

Python のコードの import を並べ替え、整形する (ファイルを書き換える)

## `format-web`

- **Usage:** `format-web`

web UI (web/) のファイルを整形し、import と CSS のプロパティを並べ替える (ファイルを書き換える)。引数にファイルを渡すと、それだけを整形する

## `lint`

- **Usage:** `lint`

Python のコードを、ファイルを書き換えずに検査する (lint・整形・モジュール間の依存・型)。

1 つの検査が失敗しても残りを実行し、最後に失敗を返す。

## `lint-web`

- **Usage:** `lint-web`

web UI (web/) を、ファイルを書き換えずに検査する (型・lint・整形)。

1 つの検査が失敗しても残りを実行し、最後に失敗を返す。

## `pre-commit`

- **Usage:** `pre-commit`

全ファイルに pre-commit の hook を実行する (CI の prek job のうち online の検査を除く部分)

## `template-diff`

- **Usage:** `template-diff`

共通ファイルを dope-corp/template の main と比べて差分を表示する
<!-- /mise-tasks -->
<!-- dprint-ignore-end -->
