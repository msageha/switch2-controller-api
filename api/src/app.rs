//! HTTP の app: endpoint と web UI の配信をまとめ、ブラウザ経由の要求と大きな body を断る。

use std::io;
use std::net::{IpAddr, SocketAddr};
use std::path::Path;
use std::sync::Arc;

use axum::body::Body;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use http_body_util::{BodyExt, LengthLimitError, Limited};
use serde_json::json;
use tokio::net::TcpListener;
use utoipa::OpenApi;

use crate::api::{self, ApiDoc};
use crate::controller::Controller;
use crate::settings::Settings;
use crate::systemd::Notifier;
use crate::web;

/// body の大きさの上限 (byte)。受け付ける最大の macro (65,536 文字) は、JSON で 1 文字を最大の 12 byte (surrogate pair の
/// \uXXXX 2 つ) で書いても収まる
const MAX_BODY_SIZE: usize = 1024 * 1024;

/// API の app。`static_directory` は web UI のビルド結果を置いた directory。
pub fn router(controller: Arc<Controller>, settings: Arc<Settings>, static_directory: &Path) -> Router {
    let api = Router::new()
        .route("/api/health", get(api::health))
        .route("/api/status", get(api::status))
        .route("/api/pair", post(api::pair))
        .route("/api/reconnect", post(api::reconnect))
        .route("/api/disconnect", post(api::disconnect))
        .route("/api/press", post(api::press))
        .route("/api/stick", post(api::stick))
        .route("/api/macro", post(api::run_macro))
        .route("/api/clear", post(api::clear))
        .with_state(controller);
    Router::new()
        .merge(api)
        .route("/openapi.json", get(|| async { Json(openapi()) }))
        .merge(web::router(static_directory))
        .layer(middleware::from_fn_with_state(
            settings,
            reject_cross_site_and_oversized_requests,
        ))
}

/// `listener` で `app` を、`shutdown` が終わるまで動かす。要求を受けられるようになったら、`notifier` で systemd に伝える
/// (unit の Type=notify)。
///
/// # Errors
///
/// systemd に伝えられないか、サーバーが失敗した。
pub async fn serve(
    listener: TcpListener,
    app: Router,
    notifier: &Notifier,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> io::Result<()> {
    notifier.notify("READY=1")?;
    axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>())
        .with_graceful_shutdown(shutdown)
        .await
}

/// API の OpenAPI の schema。
pub fn openapi() -> utoipa::openapi::OpenApi {
    let mut openapi = ApiDoc::openapi();
    // utoipa は Cargo.toml の license を写す。この API は license を定めないので、空の license を出さない
    openapi.info.license = None;
    openapi
}

fn error(status: StatusCode, detail: &str) -> Response {
    (status, Json(json!({ "detail": detail }))).into_response()
}

async fn reject_cross_site_and_oversized_requests(
    State(settings): State<Arc<Settings>>,
    request: Request,
    next: Next,
) -> Response {
    // DNS rebinding では、ブラウザは攻撃者の名前を Host に入れ、攻撃者のページと同じ origin として API に送る。IP アドレスは
    // 攻撃者の持つ名前になりえないので、名前は設定したものだけを受け付ける
    let host = request
        .headers()
        .get(header::HOST)
        .and_then(|host| host.to_str().ok())
        .unwrap_or_default();
    let Some(host_name) = host_name(host) else {
        return error(StatusCode::BAD_REQUEST, "the Host header is missing or unreadable");
    };
    if !is_allowed_host_name(&host_name, &settings) {
        return error(
            StatusCode::BAD_REQUEST,
            "host name is not allowed; add it to ALLOWED_HOSTS",
        );
    }
    // 別の origin のページは、form や body の無い POST を preflight なしで送れる (CSRF)。ブラウザはそうした要求に Origin を
    // 付けるので、API 自身の origin と違えば断る。Origin を付けない client (curl 等) は通す
    let is_safe = [Method::GET, Method::HEAD, Method::OPTIONS].contains(request.method());
    if let Some(origin) = request.headers().get(header::ORIGIN)
        && !is_safe
        && !origin
            .to_str()
            .is_ok_and(|origin| is_own_origin(origin, host, &request_scheme(&request, &settings)))
    {
        return error(StatusCode::FORBIDDEN, "cross-origin requests are not allowed");
    }
    // body を読まない endpoint (pair・disconnect 等) も、上限を超えた要求で操作しないよう、操作の前に読み切る
    let (parts, body) = request.into_parts();
    let body = match Limited::new(body, MAX_BODY_SIZE).collect().await {
        Ok(collected) => collected.to_bytes(),
        Err(error) if error.downcast_ref::<LengthLimitError>().is_some() => {
            return error_response_too_large();
        }
        Err(_) => return error(StatusCode::BAD_REQUEST, "the request body could not be read"),
    };
    next.run(Request::from_parts(parts, Body::from(body))).await
}

fn error_response_too_large() -> Response {
    error(StatusCode::PAYLOAD_TOO_LARGE, "the request body is larger than 1 MiB")
}

/// 要求の URL の scheme。TLS を終える reverse proxy (FORWARDED_ALLOW_IPS の接続元) が付けた X-Forwarded-Proto を使い、
/// 無ければ http。
fn request_scheme(request: &Request, settings: &Settings) -> String {
    let peer = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ConnectInfo(peer)| peer.ip());
    // 複数あれば、最後のもの (TLS を終える proxy が後に足した値) を使う
    let forwarded = request
        .headers()
        .get_all("x-forwarded-proto")
        .iter()
        .next_back()
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|proto| ["http", "https", "ws", "wss"].contains(proto));
    match (peer, forwarded) {
        (Some(peer), Some(proto)) if settings.forwarded_allow_ips.allows(peer) => proto.to_owned(),
        _ => "http".to_owned(),
    }
}

/// Host header のホスト名 (小文字、末尾の dot を除く)。読めなければ None。
///
/// Host は host と port だけを書く (RFC 9110 7.2)。userinfo・path・query・fragment を含む値、閉じていない IPv6 の括弧、数字で
/// ない・範囲外の port は読めない Host とする。
fn host_name(host: &str) -> Option<String> {
    if host.is_empty()
        || host.contains(['/', '?', '#', '@'])
        || host.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return None;
    }
    let (name, port) = if let Some(bracketed) = host.strip_prefix('[') {
        let (address, rest) = bracketed.split_once(']')?;
        if address.contains(['[', ']']) || rest.contains(['[', ']']) || address.parse::<std::net::Ipv6Addr>().is_err() {
            return None;
        }
        let port = match rest {
            "" => None,
            rest => Some(rest.strip_prefix(':')?),
        };
        (address, port)
    } else {
        if host.contains(['[', ']']) {
            return None;
        }
        match host.split_once(':') {
            Some((name, port)) => (name, Some(port)),
            None => (host, None),
        }
    };
    if let Some(port) = port.filter(|port| !port.is_empty())
        && !(port.bytes().all(|byte| byte.is_ascii_digit()) && port.parse::<u16>().is_ok())
    {
        return None;
    }
    // 末尾の dot は、同じ名前を DNS の完全な名前 (FQDN) で書いたもの
    let name = name.to_ascii_lowercase();
    let name = name.strip_suffix('.').unwrap_or(&name);
    (!name.is_empty()).then(|| name.to_owned())
}

/// ホスト名が、IP アドレス・localhost・ALLOWED_HOSTS のどれかか。
fn is_allowed_host_name(name: &str, settings: &Settings) -> bool {
    name == "localhost" || settings.allowed_hosts.contains(name) || name.parse::<IpAddr>().is_ok()
}

/// `origin` が、要求を受けた API 自身の origin (URL の scheme と Host) か。
fn is_own_origin(origin: &str, host: &str, scheme: &str) -> bool {
    let origin = origin.to_ascii_lowercase();
    let Some((origin_scheme, rest)) = origin.split_once(':') else {
        return false;
    };
    let Some(authority) = rest.strip_prefix("//") else {
        return false;
    };
    let authority = authority.split(['/', '?', '#']).next().unwrap_or_default();
    // 閉じていない IPv6 の括弧など、URL として読めない Origin
    if authority.contains('[') != authority.contains(']') {
        return false;
    }
    origin_scheme == scheme && authority == host.to_ascii_lowercase()
}
