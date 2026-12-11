# Switch 2 Controller API

Linux の Bluetooth アダプタで Pro Controller を模し、Nintendo Switch 2 にボタンとスティックの入力を HTTP で送る API です。
Pro Controller の模倣は [nuxbt](https://github.com/hannahbee91/nuxbt) が行い、この API は接続の管理と入力の受け付けを担います。

```mermaid
flowchart LR
    client([HTTP client]) -- "HTTP (REST)" --> api[switch2-controller-api]
    api -- "nuxbt / BlueZ" --> adapter[Bluetooth アダプタ]
    adapter -- "Bluetooth Classic (HID)" --> switch[(Switch 2)]
```

> [!WARNING]
> 認証はありません。LAN 内の誰でも Switch 2 を操作できる前提で運用してください。ブラウザで開いた外部のサイトのページからの操作 (CSRF・DNS rebinding) は断ります (「デプロイ」)。

## 動かす環境

- Debian 13 と、Bluetooth Classic (BR/EDR) に対応したアダプタ 1 つ。BLE は使いません。アダプタが複数あると、nuxbt が使うアダプタが API の起動ごとに変わりうるので、ペアリングしたアダプタと食い違います。
- input plugin が HID の L2CAP の PSM を先に取らないよう、BlueZ の plugin をすべて外して bluetoothd を動かすので、ほかの Bluetooth 機器 (キーボード等) と同じホストでは使えません。専用の VM などで動かします。
- LXC などネットワーク名前空間を分けたコンテナでは動きません。カーネルは Bluetooth のソケットをホストのネットワーク名前空間でしか作らせないためです。

## デプロイ

手元で `mise install` をしてから、ssh の接続先を `DEPLOY_HOST` に渡して実行します。接続先のユーザーは sudo を使える必要があります。

```bash
DEPLOY_HOST=<user>@<host> mise run deploy
```

`deploy/install.sh` が接続先で次を行います。

- BlueZ と、依存の build に要るパッケージを apt で入れる
- `/opt/switch2-controller-api` に venv を作り、`uv.lock` で固定した依存を入れる
- bluetoothd を plugin なしで起動する drop-in (`deploy/bluetooth-override.conf`) と、API の systemd unit (`deploy/switch2-controller-api.service`) を入れて起動する

API は `http://<host>:8000` で待ち受けます。Swagger UI は `/docs` です。

ブラウザで開いた外部のサイトのページから操作されないよう、次の要求を断ります。

- `Host` のホスト名が、IP アドレス・`localhost`・`ALLOWED_HOSTS` のどれでもない要求 (`400`)。名前 (`switch2.local` 等) で接続するなら、その名前を `ALLOWED_HOSTS` に書きます。
- `POST` で、`Origin` が API の URL と違う要求 (`403`)。curl など `Origin` を付けない client と、`/docs` の Swagger UI からの要求は通ります。
- body が 1 MiB を超える要求 (`413`)。

nuxbt の常駐プロセス (controller を管理する process と、ペアリングを承認する agent) が終わるか、再接続を見張る処理が止まると、API は非 0 で終了するか unit の watchdog に止められ、systemd が起動し直します。watchdog に止められたときは、止まった箇所として全 thread の traceback を journal に残します。

### 設定

`/etc/switch2-controller-api.env` に環境変数で書き、`sudo systemctl restart switch2-controller-api` で反映します。

| 変数             | 既定値 | 説明                                                                                                                                                                                                                                   |
| ---------------- | ------ | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `SWITCH_ADDRESS` | (なし) | 起動時と切断の後に再接続する Switch の Bluetooth アドレス。ペアリング後に `/api/status` で分かる。省略すると、ペアリングで決まった対象を、API が起動し直したとき (上の自動の起動し直しを含む) に忘れる。再接続のしかたは「接続」を参照 |
| `RETRY_INTERVAL` | `60`   | Switch に接続できないときに controller を作り直す間隔 (秒)。link key のある Switch へはこちらから再接続し、無い Switch には待ち受けを作り直す (待ち受けている間は作り直さない)                                                         |
| `ALLOWED_HOSTS`  | (なし) | IP アドレスと `localhost` のほかに受け付ける、API の URL のホスト名 (例: `switch2.local`)。カンマで区切る。ここに無い名前で接続すると `400`                                                                                            |

## 使い方

### ペアリング

1. `POST /api/pair` を送る。
2. Switch 2 で「コントローラー」→「持ちかた/順番を変える」を開く。
3. `GET /api/status` の `state` が `connected` になったら、`POST /api/press` で `a` を 1 回だけ押し、画面が閉じるまで待つ。
4. `switch_address` を `SWITCH_ADDRESS` に設定しておくと、API が起動し直した後もその Switch を再接続の対象にする (しかたは次の節)。

### 接続

| 操作                                                                                                                                                                      | Endpoint               |
| ------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------- |
| 接続状態 (`state`・再接続の対象の `switch_address`・直近の `error`・player 番号の `player`・実行を待つ入力の秒数の `pending_input_seconds`・BlueZ から読んだ `bluetooth`) | `GET /api/status`      |
| ペアリングを待つ                                                                                                                                                          | `POST /api/pair`       |
| 再接続の対象の Switch へ接続し直す。link key の無い Switch には待ち受けを作り直す (body と `switch_address` は省略可)                                                     | `POST /api/reconnect`  |
| 切断し、自動の再接続も止める                                                                                                                                              | `POST /api/disconnect` |

接続が切れると、nuxbt が同じ Switch へ 2 回まで再接続を試し (`state` は `reconnecting`)、失敗すると待ち受け (`connecting`) に移ります。その後の動きは、再接続の対象の link key を BlueZ が保存しているか (`/api/status` の `bluetooth.switch_bonded`) で変わります。

- 保存しているとき: `RETRY_INTERVAL` 秒ごとに controller を作り直し、こちらから再接続を試します。
- 保存していないとき: こちらからは接続せず、待ち受けを続けて本体からの再接続・再ペアリングを待ちます。Switch 2 はペアリングで No Bonding を指定するので、BlueZ は link key を保存せず、こちらから接続しても認証できません。本体から接続してこなければ、「持ちかた/順番を変える」を開いて再ペアリングし、ペアリングの手順 3 と同じく `a` を 1 回押して画面を閉じます。

controller の process が落ちると `state` は `crashed` になり、理由を `error` と journal に残します。再接続の対象があれば、`RETRY_INTERVAL` 秒以内に controller を作り直します。

Switch 2 がスリープ中は再接続できません。Switch 2 のスリープは、この API が模す Switch 1 世代の Pro Controller では解除できないので、本体の電源ボタンか Joy-Con 2・Switch 2 の Pro Controller で解除します。こちらから再接続するときは、「持ちかた/順番を変える」の画面を閉じておきます。

再ペアリングでも繋がらない (本体が以前の key で接続を繰り返し、`state` が `connecting` のまま) ときは、次の順に試します。

1. Switch 2 の電源を切って入れ直す (スリープでは足りない)。
2. Switch 2 の「設定」→「コントローラーと周辺機器」→「コントローラーとの通信を切る」の後、「持ちかた/順番を変える」から再ペアリングする。純正品を含め、登録済みのコントローラーはすべて解除される。
3. アダプタの Bluetooth アドレスを変え、新しいコントローラーとして再ペアリングする。変え方はアダプタによる (`btmgmt public-addr`、Broadcom の vendor command 等)。

### 入力

`/api/clear` を除く入力は、Switch に接続しているときだけ受け付け、未接続なら `409` を返します。`202` は入力の列に積んだことを示し、Switch に届いたかは示しません。接続が切れると、再接続の後に古い入力を流さないよう、積んであった入力を捨てます。

実行を待つ入力が 60 秒分を超えている間は、新しい入力を `429` で断り、受け付けられるようになるまでの見込みの秒数を `Retry-After` で返します。待つ秒数は、実行中と待っている入力の各行の秒数から見積もり、0 秒の行も 1 行ごとに約 7.6 ms (nuxbt が入力を進める周期) かかるものとして数えます。今の見込みは `/api/status` の `pending_input_seconds` で分かります。1 つの macro は 60 秒より長くても受け付けます。すぐに次の入力を送るときは、`/api/clear` で待っている入力を捨てます。

```bash
curl -X POST http://<host>:8000/api/press -H 'Content-Type: application/json' -d '{"buttons": ["a"]}'
curl -X POST http://<host>:8000/api/stick -H 'Content-Type: application/json' -d '{"stick": "left", "x": 0, "y": 100, "duration": 0.5}'
curl -X POST http://<host>:8000/api/macro -H 'Content-Type: application/json' -d '{"macro": "LOOP 3\n  A 0.1s\n  0.2s"}'
curl -X POST http://<host>:8000/api/clear
```

| Endpoint          | Body                                                                                                                                   |
| ----------------- | -------------------------------------------------------------------------------------------------------------------------------------- |
| `POST /api/press` | `buttons` (同時に押すボタン)・`duration` (秒、既定 0.1)                                                                                |
| `POST /api/stick` | `stick` (`left` / `right`)・`x`・`y` (-100〜100、右・上が正)・`duration` (秒、既定 0.3)                                                |
| `POST /api/macro` | `macro` (書式は下記)                                                                                                                   |
| `POST /api/clear` | なし。実行中と待ち行列の入力を捨て、押している入力を離す (次の入力は 0.05 秒後から始まる。接続は保つ)。未接続なら何もせず `202` を返す |

ボタン名は `a` `b` `x` `y` `l` `r` `zl` `zr` `plus` `minus` `home` `capture` `l3` `r3` `up` `down` `left` `right` です。

macro は、1 行に同時に入れる入力と、それを続ける秒数を書きます (例: `A B 0.1s`、`L_STICK@+100-050 0.5s`、待つだけなら `0.2s`)。

- 入力の名前は `A` `B` `X` `Y` `L` `R` `ZL` `ZR` `PLUS` `MINUS` `HOME` `CAPTURE` `L_STICK_PRESS` `R_STICK_PRESS` `DPAD_UP` `DPAD_DOWN` `DPAD_LEFT` `DPAD_RIGHT` です。スティックは `L_STICK@` / `R_STICK@` の後に x と y (右・上が正) を符号付きの 3 桁で書きます。
- `LOOP <回数>` は続く行を回数 (0〜99999) だけ繰り返し、`HOLD <入力>` は続く行の間その入力を押し続けます (前後に、その入力だけを押す 0.05 秒の行が入ります)。同じスティックを `HOLD` と続く行の両方で指定すると、続く行の値を使います。続く行は `LOOP`・`HOLD` の行より深く字下げ (空白かタブ) し、同じ段の行は同じ字下げにします。入れ子は 16 段までです。
- `#` で始まる行はコメントとして無視します。改行は LF か CRLF に限り、コメント以外の行は、表示できる ASCII 文字とタブに限ります。
- 秒数は小数 3 桁・1 行 60 秒まで、スティックの値は ±100 までです。
- 最後の行で入力を押したままなら、続けて送った入力と 1 回の長押しにつながらないよう、0.05 秒離す行を足します。`LOOP` と `HOLD` を展開した後の行数は、足した行を含めて 1〜10,000 行です。

macro は 65,536 文字までです。合わない macro には、ほかの検証の誤りと同じ形の `422` を返し、理由 (行に原因があれば行番号) を `detail` の `msg` に入れます。

## 開発

[mise](https://mise.jdx.dev/) を使います。

```bash
mise trust    # このディレクトリの mise.toml を信頼する (初回のみ)
mise install  # mise.lock で固定した版のツールを入れ、git hook (pre-commit / commit-msg) を登録する
```

main を checkout したままの `git commit` は hook が止めるので、作業はブランチで行います。commit 時の hook は整形 (dprint・ruff)・lint (ruff・shellcheck・jactionlint・zizmor・typos)・staged の差分の secret スキャン (gitleaks)・commit message の検査 (commitlint、Conventional Commits) を行います。CI (`.github/workflows/`) は PR ごとに同じ hook を全ファイルに実行し、Debian 13 の container で本番と同じ手順による依存の build と import (`mise run check-runtime`)、全履歴の secret スキャン、PR タイトルの検査も行います。

nuxbt が依存する dbus-python と PyGObject は Linux でしか build できないので、手元の検査は dev の依存 (ruff) だけで行い、API は Linux で動かして確かめます。

### 依存の更新

[Renovate](https://docs.renovatebot.com/) が [dope-corp/.github の preset](https://github.com/dope-corp/.github/blob/main/renovate-preset.json) で、毎週月曜 9 時前 (Asia/Tokyo) に更新の PR を作ります。版の更新は公開から 7 日たってから PR になります。

| 対象                                       | 7 日の猶予をかける設定                        |
| ------------------------------------------ | --------------------------------------------- |
| Renovate が作る版の更新の PR               | preset の `minimumReleaseAge`                 |
| `uv.lock` の再解決 (`lockFileMaintenance`) | `pyproject.toml` の `[tool.uv] exclude-newer` |
| 手元の `mise use` / `mise upgrade`         | `mise.toml` の `minimum_release_age`          |

次は 7 日を待たずに PR になります。脆弱性の alert による更新 (自動では merge しない)、dope-corp/.github の preset と reusable workflow の更新 (minor / patch は自動で merge する)、action の同じ tag のまま commit SHA だけが変わる更新 (digest) です。Docker の image の digest は、Docker Hub がその tag を最後に push した時刻から 7 日を待ちます。prek が hook 用に作る隔離環境 (commitlint 等) の推移的な依存にも猶予はかかりません。

minor / patch、`uv.lock` の再解決、CI の verify job が使う Debian の image の digest は、CI が通れば Renovate が自動で merge します。nuxbt は `nuxbt_patches.py` が内部を差し替えるので版を固定し、更新の PR は自動で merge しません。差し替えが今も効くかを確かめ、`src/switch2_controller_api/nuxbt_patches.py` の `_PATCHED_NUXBT_VERSION` を同じ PR で新しい版に変えてから、手で merge します (変えないと import で止まり、CI の verify job が落ちます)。`.python-version` の Python の minor は、nuxbt 等の対応を確かめてから手で上げます。`mise.toml` の `[tools]` を手で変えたら、`mise lock` で `mise.lock` を追従させて同じ commit に含めます。

共通ファイルは [dope-corp/template](https://github.com/dope-corp/template) から取り込んでいます。`mise run template-diff` で template の main との差分を表示します。

### タスク

`mise run <task>` で実行します。一覧は `mise.toml` の `[tasks]` から hook が生成します。

<!-- dprint-ignore-start -->
<!-- mise-tasks -->
## `check-runtime`

- **Usage:** `check-runtime`

本番と同じ手順 (deploy/stage.sh と deploy/build-venv.sh) で依存を入れ、API のモジュールを import できるかを確かめる (CI の verify job と同じ)。

Debian 13 で root として実行する (apt で build 用のパッケージを入れる)。

## `deploy`

- **Usage:** `deploy`

DEPLOY_HOST (ssh の接続先) に API を入れて起動し直す。

接続先は Debian 13 で、Bluetooth のアダプタを持ち、ssh のユーザーが sudo を使えること。

## `docs`

- **Usage:** `docs`

README.md のタスク一覧を mise.toml から生成し直す

## `format`

- **Usage:** `format`

Python のコードの import を並べ替え、整形する (ファイルを書き換える)

## `lint`

- **Usage:** `lint`

Python のコードを、ファイルを書き換えずに検査する

## `pre-commit`

- **Usage:** `pre-commit`

全ファイルに pre-commit の hook を実行する (CI の prek job のうち online の検査を除く部分)

## `template-diff`

- **Usage:** `template-diff`

共通ファイルを dope-corp/template の main と比べて差分を表示する
<!-- /mise-tasks -->
<!-- dprint-ignore-end -->
