//! ブラウザで開いた外部のサイトのページから操作させない防御 (README「デプロイ」) と、要求が API に届くこと (Swagger UI を含む)。

mod support;

use std::net::{Ipv4Addr, Ipv6Addr};

use axum::body::Body;
use axum::http::StatusCode;
use futures_util::stream;
use proptest::prelude::*;
use serde_json::Value;
use support::{BASE_URL, Options, TestApi, with_fresh_api};

const ALLOWED_NAME: &str = "switch2.local";

fn allowing(names: &[&str]) -> Options {
    Options {
        allowed_hosts: names.iter().map(|name| (*name).to_owned()).collect(),
        ..Options::default()
    }
}

#[test]
fn health_answers_without_touching_bluetooth() {
    let api = TestApi::new();
    let client = api.start();
    let queries = api.switches.queries();
    let response = client.get("/api/health");
    assert_eq!(api.switches.queries(), queries);
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.json(), serde_json::json!({"status": "ok"}));
}

#[test]
fn swagger_ui_and_the_openapi_schema_of_every_endpoint_are_served() {
    let api = TestApi::new();
    let client = api.start();
    assert_eq!(client.get("/docs").status, StatusCode::OK);
    let schema = client.get("/openapi.json");
    assert_eq!(schema.status, StatusCode::OK);
    let schema: Value = schema.json();
    for path in [
        "/api/health",
        "/api/metrics",
        "/api/status",
        "/api/pair",
        "/api/reconnect",
        "/api/disconnect",
        "/api/press",
        "/api/stick",
        "/api/macro",
        "/api/clear",
    ] {
        assert!(schema["paths"].get(path).is_some(), "{path}");
    }
}

#[test]
fn request_with_ip_address_localhost_or_allowed_name_is_served() {
    let api = TestApi::new();
    let client = api.start_with(allowing(&[ALLOWED_NAME]));
    // 末尾に dot の付いた名前 (FQDN) も同じ名前として扱う
    for host in [
        "127.0.0.1:8000",
        "[::1]:8000",
        "localhost:8000",
        "LOCALHOST",
        "switch2.local:8000",
        "Switch2.Local",
        "switch2.local.:8000",
        "localhost.",
    ] {
        assert_eq!(
            client.get_with("/api/health", &[("host", host)]).status,
            StatusCode::OK,
            "{host}"
        );
    }
}

#[test]
fn request_with_other_or_unreadable_host_is_rejected() {
    let api = TestApi::new();
    let client = api.start_with(allowing(&[ALLOWED_NAME]));
    // DNS rebinding では、ブラウザは攻撃者の名前を Host に入れる。ほかは読めない Host
    for host in [
        "attacker.example",
        "switch2.local.attacker.example",
        "",
        "[::1",
        "localhost:abc",
        "localhost:65536",
    ] {
        let status = client.get_with("/api/health", &[("host", host)]).status;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{host:?}");
    }
}

#[test]
fn post_from_another_origin_is_rejected_without_effect() {
    for origin in [
        "http://attacker.example",
        "http://127.0.0.1:9000",
        "https://127.0.0.1:8000",
        "null",
        "http://[",
    ] {
        let api = TestApi::new();
        let client = api.start();
        let response = client.post_with("/api/pair", &[("origin", origin)], Body::empty());
        assert_eq!(response.status, StatusCode::FORBIDDEN, "{origin}");
        assert_eq!(api.switches.created(), Vec::<Option<String>>::new());
    }
}

#[test]
fn post_from_the_api_origin_or_without_origin_is_served() {
    for origin in [None, Some(BASE_URL)] {
        let api = TestApi::new();
        let client = api.start();
        let headers: Vec<(&str, &str)> = origin.map(|origin| ("origin", origin)).into_iter().collect();
        let response = client.post_with("/api/pair", &headers, Body::empty());
        assert_eq!(response.status, StatusCode::ACCEPTED, "{origin:?}");
        assert_eq!(api.switches.created(), vec![None]);
    }
}

#[test]
fn body_over_one_mebibyte_is_rejected_without_effect() {
    let size = 1024 * 1024 + 1024;
    let with_length = || Body::from(vec![b'x'; size]);
    let chunked = || {
        Body::from_stream(stream::iter(
            (0..size / 1024).map(|_| Ok::<_, std::io::Error>(vec![b'x'; 1024])),
        ))
    };
    for body in [with_length(), chunked()] {
        let api = TestApi::new();
        let client = api.start();
        assert_eq!(
            client.post_with("/api/pair", &[], body).status,
            StatusCode::PAYLOAD_TOO_LARGE
        );
        assert_eq!(api.switches.created(), Vec::<Option<String>>::new());
    }
}

/// ALLOWED_HOSTS に書けるホスト名。最後の label を英字で始め、IP アドレスにならないようにする
fn host_names() -> impl Strategy<Value = String> {
    "([a-z0-9]([a-z0-9-]{0,6}[a-z0-9])?\\.){0,3}[a-z]([a-z0-9-]{0,7}[a-z0-9])?"
        .prop_filter("not localhost", |name| name != "localhost")
}

fn ip_addresses() -> impl Strategy<Value = String> {
    prop_oneof![
        any::<u32>().prop_map(|address| Ipv4Addr::from(address).to_string()),
        any::<u128>().prop_map(|address| format!("[{}]", Ipv6Addr::from(address))),
    ]
}

/// Origin の property では、同じ origin かの判断が仕様の比べ方と分かれうる書き方 (既定の port 80・443 の省略) を避けるため、
/// port を 1024 以上に限る
fn ports() -> impl Strategy<Value = u16> {
    1024u16..=u16::MAX
}

/// `text` の英字を、大文字と小文字のどちらでも書いたもの。
fn cased(text: String) -> impl Strategy<Value = String> {
    let length = text.len();
    prop::collection::vec(any::<bool>(), length).prop_map(move |upper| {
        text.chars()
            .zip(upper)
            .map(|(character, upper)| {
                if upper {
                    character.to_ascii_uppercase()
                } else {
                    character
                }
            })
            .collect()
    })
}

/// `host` を、大文字と小文字と port を変えて書いた Host。
fn host_header(host: String) -> impl Strategy<Value = String> {
    (cased(host), prop::option::of(any::<u16>()))
        .prop_map(|(written, port)| port.map_or(written.clone(), |port| format!("{written}:{port}")))
}

/// ホスト名 `name` と、同じ名前の FQDN 表記 (末尾の dot)。
fn with_or_without_trailing_dot(name: String) -> impl Strategy<Value = String> {
    let dotted = format!("{name}.");
    prop::sample::select(vec![name, dotted])
}

fn authority(name: &str, port: Option<u16>) -> String {
    port.map_or(name.to_owned(), |port| format!("{name}:{port}"))
}

fn options_allowing(names: &[String]) -> Options {
    Options {
        allowed_hosts: names.to_vec(),
        ..Options::default()
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(100))]

    #[test]
    fn request_with_any_ip_address_localhost_or_allowed_name_is_served(
        (allowed, host) in prop::collection::btree_set(host_names(), 1..=3).prop_flat_map(|allowed| {
            let names: Vec<String> = ["localhost".to_owned()].into_iter().chain(allowed.iter().cloned()).collect();
            let name = prop_oneof![ip_addresses(), prop::sample::select(names).prop_flat_map(with_or_without_trailing_dot)];
            (Just(allowed), name.prop_flat_map(host_header))
        }),
    ) {
        let allowed: Vec<String> = allowed.into_iter().collect();
        let status = with_fresh_api(options_allowing(&allowed), |client, _| {
            client.get_with("/api/health", &[("host", &host)]).status
        });
        prop_assert_eq!(status, StatusCode::OK, "{} with {:?}", host, allowed);
    }

    #[test]
    fn request_with_a_name_not_allowed_is_rejected_without_effect(
        (allowed, host) in prop::collection::btree_set(host_names(), 0..=3).prop_flat_map(|allowed| {
            let excluded = allowed.clone();
            let name = host_names()
                .prop_filter("not allowed", move |name| !excluded.contains(name))
                .prop_flat_map(with_or_without_trailing_dot);
            (Just(allowed), name.prop_flat_map(host_header))
        }),
    ) {
        let allowed: Vec<String> = allowed.into_iter().collect();
        let (health, pair, created) = with_fresh_api(options_allowing(&allowed), |client, switches| {
            let health = client.get_with("/api/health", &[("host", &host)]).status;
            let pair = client.post_with("/api/pair", &[("host", &host)], Body::empty()).status;
            (health, pair, switches.created())
        });
        prop_assert_eq!(health, StatusCode::BAD_REQUEST);
        prop_assert_eq!(pair, StatusCode::BAD_REQUEST);
        prop_assert!(created.is_empty());
    }

    #[test]
    fn post_from_the_origin_of_the_url_it_is_sent_to_is_served(
        (allowed, host, origin) in (host_names(), prop::option::of(ports())).prop_flat_map(|(allowed, port)| {
            let name = prop_oneof![ip_addresses(), prop::sample::select(vec!["localhost".to_owned(), allowed.clone()])];
            (Just(allowed), name.prop_map(move |name| authority(&name, port)))
                .prop_flat_map(|(allowed, host)| (Just(allowed), Just(host.clone()), cased(format!("http://{host}"))))
        }),
    ) {
        let status = with_fresh_api(options_allowing(&[allowed]), |client, _| {
            client.post_with("/api/pair", &[("host", &host), ("origin", &origin)], Body::empty()).status
        });
        prop_assert_eq!(status, StatusCode::ACCEPTED);
    }

    #[test]
    fn post_from_an_origin_differing_in_scheme_name_or_port_is_rejected_without_effect(
        allowed in host_names(),
        port in prop::option::of(ports()),
        changes in prop::collection::btree_set(prop::sample::select(vec!["scheme", "name", "port"]), 1..=3),
        name_choice in prop_oneof![ip_addresses(), Just("localhost".to_owned()), Just(String::new())],
        other_name in prop_oneof![ip_addresses(), Just("localhost".to_owned()), host_names()],
        fallback_name in host_names(),
        other_port in prop::option::of(ports()),
        fallback_port in ports(),
    ) {
        // 空の name_choice は、ALLOWED_HOSTS の名前を使う
        let name = if name_choice.is_empty() { allowed.clone() } else { name_choice };
        let scheme = if changes.contains("scheme") { "https" } else { "http" };
        let other_name = if !changes.contains("name") {
            name.clone()
        } else if other_name != name {
            other_name
        } else if fallback_name != name {
            fallback_name
        } else {
            format!("{fallback_name}x")
        };
        let other_port = if !changes.contains("port") {
            port
        } else if other_port != port {
            other_port
        } else {
            match port {
                None => Some(fallback_port),
                Some(_) => None,
            }
        };
        let host = authority(&name, port);
        let origin = format!("{scheme}://{}", authority(&other_name, other_port));
        let (status, created) = with_fresh_api(options_allowing(&[allowed]), |client, switches| {
            let status = client.post_with("/api/pair", &[("host", &host), ("origin", &origin)], Body::empty()).status;
            (status, switches.created())
        });
        prop_assert_eq!(status, StatusCode::FORBIDDEN, "{} from {}", host, origin);
        prop_assert!(created.is_empty());
    }
}
