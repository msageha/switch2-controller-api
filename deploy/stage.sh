#!/usr/bin/env bash
# API の実行ファイル (Linux の musl の静的な binary) と、その中の nuxbt から移植したコードの license の表示と、web UI (web/) の
# ビルド結果を、deploy/install.sh に渡す一式 (REVISION を除く) として 1 つ目の引数のディレクトリに作る。2 つ目の引数は、実行ファイルを動かす host の CPU (uname -m の x86_64 か aarch64)。
# 本番 (mise run deploy) と CI (mise run check-runtime) が同じ一式を使うよう、両方がこれを使う。
set -euo pipefail

machine="$2"
case "${machine}" in
  x86_64 | aarch64) ;;
  *)
    echo "unsupported CPU ${machine}: the API runs on x86_64 or aarch64" >&2
    exit 1
    ;;
esac
mkdir -p "$1"
dest="$(CDPATH='' cd -- "$1" && pwd)"
CDPATH='' cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.."

pnpm --dir web install --frozen-lockfile --silent
pnpm --dir web run build
target="${machine}-unknown-linux-musl"
# 出力先は、手元の CARGO_TARGET_DIR 等によらず、下で取り出す api/target にする
(cd ./api && cargo build --quiet --release --locked --target "${target}" --target-dir target --bin switch2-controller-api)
cp "api/target/${target}/release/switch2-controller-api" "${dest}/"
# 実行ファイルは nuxbt (MIT License) から移植したコードを含むので、その著作権の表示を一緒に置く
cp api/src/system/NUXBT-LICENSE "${dest}/"
# 実行ファイルは、同じ directory の static/ の web UI を配信する
mkdir -p "${dest}/static"
cp -R web/dist/. "${dest}/static/"
cp -R deploy "${dest}/"
