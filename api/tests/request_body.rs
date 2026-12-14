//! body を受け取る endpoint (/api/reconnect・/api/press・/api/stick・/api/macro・/api/clear) が、JSON として読めない body と
//! JSON でない Content-Type を断ること (OpenAPI の 400・415)。

mod support;

use axum::body::Body;
use axum::http::StatusCode;
use serde_json::{Value, json};
use support::{BONDED, BONDED_SWITCH, TestApi};

/// body を受け取る endpoint と、受け付けられる body。/api/reconnect と /api/clear は body を省ける
fn endpoints() -> [(&'static str, Value); 5] {
    [
        ("/api/reconnect", json!({"switch_address": BONDED_SWITCH})),
        ("/api/press", json!({"buttons": ["a"]})),
        ("/api/stick", json!({"stick": "right", "x": 0, "y": 100})),
        ("/api/macro", json!({"macro": "A 0.1s"})),
        ("/api/clear", json!({})),
    ]
}

fn assert_string_detail(reply: &support::Reply, path: &str) {
    assert!(reply.json()["detail"].is_string(), "{path}");
}

/// 断った要求が、接続 (input_epoch) と再接続の対象を変えていないことを確かめるための値
fn connection(client: &support::Client) -> (Value, Value) {
    let status = client.status();
    (status["input_epoch"].clone(), status["switch_address"].clone())
}

#[test]
fn body_without_a_json_content_type_returns_415() {
    let api = TestApi::new();
    let client = api.start_connected();
    let before = connection(&client);
    for (path, body) in endpoints() {
        // +json の subtype を受け付けるのは application/ のときだけ
        for headers in [
            &[][..],
            &[("content-type", "text/plain")][..],
            &[("content-type", "text/example+json")][..],
        ] {
            let reply = client.post_with(path, headers, Body::from(body.to_string()));
            assert_eq!(reply.status, StatusCode::UNSUPPORTED_MEDIA_TYPE, "{path} {headers:?}");
            assert_string_detail(&reply, path);
        }
    }
    assert!(api.switches.sent().is_empty());
    assert_eq!(connection(&client), before);
}

#[test]
fn body_that_is_not_valid_json_returns_400() {
    let api = TestApi::new();
    let client = api.start_connected();
    let before = connection(&client);
    for (path, _) in endpoints() {
        let reply = client.post_with(path, &[("content-type", "application/json")], Body::from("{"));
        assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{path}");
        assert_string_detail(&reply, path);
    }
    assert!(api.switches.sent().is_empty());
    assert_eq!(connection(&client), before);
}

#[test]
fn json_body_that_is_not_an_object_returns_422() {
    let api = TestApi::new();
    let client = api.start_connected();
    for (path, _) in endpoints() {
        let reply = client.post_with(path, &[("content-type", "application/json")], Body::from("[]"));
        assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY, "{path}");
    }
    assert!(api.switches.sent().is_empty());
}

#[test]
fn body_with_a_json_structured_syntax_suffix_is_accepted() {
    for (path, body) in endpoints() {
        let api = TestApi::new();
        api.switches.set_device(BONDED_SWITCH, BONDED);
        let client = api.start_connected();
        let reply = client.post_with(
            path,
            &[("content-type", "application/vnd.example+json")],
            Body::from(body.to_string()),
        );
        assert_eq!(reply.status, StatusCode::ACCEPTED, "{path}");
    }
}
