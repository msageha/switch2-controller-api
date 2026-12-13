// @ts-check

import { env } from "node:process";

import react from "@astrojs/react";
import tailwindcss from "@tailwindcss/vite";
import { defineConfig } from "astro/config";

export default defineConfig({
  // ビルドした静的ファイルは、API と同じ origin の `/static/` の下で配信される
  // (`api/src/switch2_controller_api/main.py` の `/static` の mount)。
  base: "/static",
  // astro dev は、文書で案内する URL (http://127.0.0.1:4321/static/) で開けるよう、IPv4 の loopback で待ち受ける。
  // 既定の localhost は、IPv6 を優先する環境で ::1 だけを待ち受ける。
  // 開発サーバーの画面も実際の Switch を操作できるので、本番 (web.py) と同じく別のサイトのページに埋め込ませない。
  server: { host: "127.0.0.1", headers: { "Content-Security-Policy": "frame-ancestors 'none'" } },
  // Astro がビルド時に、インラインの script と style の hash を計算して、各ページの <meta http-equiv> に出す。
  // meta では frame-ancestors を指定できないので、それは API が静的ファイルの応答ヘッダに付ける
  // (`api/src/switch2_controller_api/web.py`)。
  security: {
    csp: {
      directives: [
        "default-src 'self'",
        "object-src 'none'",
        "base-uri 'self'",
        "form-action 'self'",
      ],
    },
  },
  // Markdown を使わない。既定のコードの色付け (Shiki) はインラインの style を出し、CSP と合わないとビルドが警告する。
  markdown: { syntaxHighlight: false },
  integrations: [react()],
  vite: {
    plugins: [tailwindcss()],
    server: {
      // astro dev だけ API と origin が分かれるので、API_URL の API へ proxy する (`mise run dev-web`)。
      // Host を書き換えない (changeOrigin を付けない)。API は Origin を Host と比べ、違えば POST を断る。
      // 文字列で書くと Vite は changeOrigin を有効にして Host を API の host に替えるので、対象を明示する
      proxy:
        env.API_URL === undefined ? {} : { "/api": { target: env.API_URL, changeOrigin: false } },
    },
  },
});
