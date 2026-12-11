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

```bash
mise install
mise run lint    # ruff の検査
mise run format  # ruff の整形
```

nuxbt が依存する dbus-python と PyGObject は Linux でしか build できないので、API は Linux で動かして確かめます。
