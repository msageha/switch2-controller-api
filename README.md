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
> 認証はありません。LAN 内の誰でも Switch 2 を操作できる前提で運用してください。

## 動かす環境

- Debian 13 と、Bluetooth Classic (BR/EDR) に対応したアダプタ。BLE は使いません。
- BlueZ の input plugin を外して bluetoothd を動かすので、ほかの Bluetooth 機器 (キーボード等) と同じホストでは使えません。専用の VM などで動かします。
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

### 設定

`/etc/switch2-controller-api.env` に環境変数で書き、`sudo systemctl restart switch2-controller-api` で反映します。

| 変数             | 既定値 | 説明                                                                                             |
| ---------------- | ------ | ------------------------------------------------------------------------------------------------ |
| `SWITCH_ADDRESS` | (なし) | 起動時と切断時に再接続する Switch 2 の Bluetooth アドレス。ペアリング後に `/api/status` で分かる |
| `RETRY_INTERVAL` | `60`   | Switch に接続できないときに再接続を試す間隔 (秒)                                                 |

## 使い方

### ペアリング

1. `POST /api/pair` を送る。
2. Switch 2 で「コントローラー」→「持ちかた/順番を変える」を開く。
3. `GET /api/status` の `state` が `connected` になれば完了。`switch_address` を `SWITCH_ADDRESS` に設定しておくと、再起動後も自動で再接続する。

### 接続

| 操作                                                                | Endpoint               |
| ------------------------------------------------------------------- | ---------------------- |
| 接続状態 (`state`・再接続の対象の `switch_address`・直近の `error`) | `GET /api/status`      |
| ペアリングを待つ                                                    | `POST /api/pair`       |
| 登録済みの Switch へ接続し直す (`switch_address` は省略可)          | `POST /api/reconnect`  |
| 切断し、自動の再接続も止める                                        | `POST /api/disconnect` |

接続が切れると、`RETRY_INTERVAL` 秒ごとに再接続を試します。Switch 2 がスリープ中か、「持ちかた/順番を変える」の画面を開いている間は再接続できません。

### 入力

入力は Switch に接続しているときだけ受け付け、未接続なら `409` を返します。`202` は入力の列に積んだことを示し、Switch に届いたかは示しません。

```bash
curl -X POST http://<host>:8000/api/press -H 'Content-Type: application/json' -d '{"buttons": ["a"]}'
curl -X POST http://<host>:8000/api/stick -H 'Content-Type: application/json' -d '{"stick": "left", "x": 0, "y": 100, "duration": 0.5}'
curl -X POST http://<host>:8000/api/macro -H 'Content-Type: application/json' -d '{"macro": "LOOP 3\n  A 0.1s\n  0.2s"}'
```

| Endpoint          | Body                                                                                          |
| ----------------- | --------------------------------------------------------------------------------------------- |
| `POST /api/press` | `buttons` (同時に押すボタン)・`duration` (秒、既定 0.1)                                       |
| `POST /api/stick` | `stick` (`left` / `right`)・`x`・`y` (-100〜100、右・上が正)・`duration` (秒、既定 0.3)       |
| `POST /api/macro` | `macro` (nuxbt の macro。1 行に同時に入れる入力と秒数。`LOOP <回数>`・`HOLD <入力>` も使える) |

ボタン名は `a` `b` `x` `y` `l` `r` `zl` `zr` `plus` `minus` `home` `capture` `l3` `r3` `up` `down` `left` `right` です。
macro の中では nuxbt の名前 (`A`・`ZL`・`DPAD_UP`・`L_STICK_PRESS`・`L_STICK@+100-050` 等) を使います。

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

minor / patch、`uv.lock` の再解決、CI の verify job が使う Debian の image の digest は、CI が通れば Renovate が自動で merge します。`.python-version` の Python の minor は、nuxbt 等の対応を確かめてから手で上げます。`mise.toml` の `[tools]` を手で変えたら、`mise lock` で `mise.lock` を追従させて同じ commit に含めます。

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
