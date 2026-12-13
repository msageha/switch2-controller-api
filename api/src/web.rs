//! web UI (リポジトリ直下の `web/`) のビルド結果と、API の説明の画面 (Swagger UI) の配信。

use std::path::Path;

use axum::Router;
use axum::extract::Request;
use axum::http::{HeaderValue, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{Html, Redirect, Response};
use axum::routing::get;
use tower_http::services::{ServeDir, ServeFile};

/// web UI の build は、名前に内容の hash を含むファイルをこのディレクトリに置く
const HASHED_PREFIX: &str = "/static/_astro/";

/// `static_directory` の下のファイルを /static/ で返し、/ を /static/ へ移す。/docs で Swagger UI を返す。
pub fn router(static_directory: &Path) -> Router {
    let files = ServeDir::new(static_directory)
        // directory の末尾に / を足す redirect の移り先に、mount した /static を付ける
        .redirect_path_prefix("/static")
        .not_found_service(ServeFile::new(static_directory.join("404.html")));
    Router::new()
        .route("/", get(|| async { Redirect::temporary("/static/") }))
        .route("/docs", get(|| async { Html(SWAGGER_UI) }))
        .nest_service("/static", files)
        .layer(middleware::from_fn(add_page_headers))
}

/// web UI と Swagger UI の画面に、埋め込みを禁じるヘッダと、static/ の下のファイルのキャッシュの有効期間を付ける。
///
/// 名前に内容の hash を含むファイルは中身が変わらないので、検証させずに 1 年使わせる。HTML などの hash を含まないファイルは、
/// 使うたびに検証させる。Cache-Control が無いと、ブラウザは Last-Modified からの経過時間で鮮度を推定して古い HTML を使い続け、
/// deploy し直した後に、古い HTML が指す (ビルドで消えた) hash 付きのファイルを読めなくなる。
async fn add_page_headers(request: Request, next: Next) -> Response {
    let path = request.uri().path().to_owned();
    let mut response = next.run(request).await;
    let is_static = path.starts_with("/static");
    if !is_static && path != "/docs" {
        return response;
    }
    // どちらの画面からも Switch を操作できるので、別のサイトのページに埋め込ませない (clickjacking の防止)。ページの
    // <meta> の CSP では frame-ancestors を指定できないので、ヘッダで付ける
    response.headers_mut().insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("frame-ancestors 'none'"),
    );
    if is_static {
        // 失敗の応答 (404 等) は、同じ名前のファイルが後で置かれうるので、長く使わせない
        let cacheable = response.status().is_success() || response.status() == StatusCode::NOT_MODIFIED;
        let cache_control = if cacheable && path.starts_with(HASHED_PREFIX) {
            "max-age=31536000, immutable"
        } else {
            "no-cache"
        };
        response
            .headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static(cache_control));
    }
    response
}

/// /openapi.json を表示する Swagger UI。script と style は CDN から読む。API と同じ origin で動き、認証の無い API を操作
/// できるので、版を固定し、npm に公開された package と同じ中身であることを integrity (SRI) で確かめさせる。版を上げるときは、
/// 公開から 7 日たった版にし、integrity を新しい file の sha384 に替える。
const SWAGGER_UI: &str = r##"<!doctype html>
<html>
<head>
<meta charset="utf-8">
<title>Switch 2 Controller API - Swagger UI</title>
<link rel="icon" href="/static/favicon.svg" type="image/svg+xml">
<link rel="stylesheet" href="https://cdn.jsdelivr.net/npm/swagger-ui-dist@5.36.0/swagger-ui.css" integrity="sha384-z/AtSaOHGn5MJ5auAHXUypohywlIWLBZo1jeGmhdpVIbCnFhxAH92cwdV41oyINc" crossorigin="anonymous">
</head>
<body>
<div id="swagger-ui"></div>
<script src="https://cdn.jsdelivr.net/npm/swagger-ui-dist@5.36.0/swagger-ui-bundle.js" integrity="sha384-fUpRgC19yPykTqzdrUbdAg8NTiu16NEKf9U12J+IJWCg8/1mEI8f2+PEIz60Wyd+" crossorigin="anonymous"></script>
<script>
SwaggerUIBundle({ url: "/openapi.json", dom_id: "#swagger-ui" });
</script>
</body>
</html>
"##;
