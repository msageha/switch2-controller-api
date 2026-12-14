//! body を受け取る endpoint (/api/reconnect・/api/press・/api/stick・/api/macro・/api/clear) が、JSON でない Content-Type を
//! 415、JSON として読めない body を 400、JSON の配列を 422 で断り、断った要求で何も変えないこと。

mod support;

use axum::body::Body;
use axum::http::StatusCode;
use serde_json::{Value, json};
use support::{BONDED, BONDED_SWITCH, Client, PAIRED_SWITCH, TestApi};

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

/// Switch 2 と接続した API。今の再接続の対象と BONDED_SWITCH の link key を持たせ、/api/reconnect が接続し直せるようにする
/// (link key が無いと、接続中の再接続は何も変えずに 409 になり、断った要求が接続を変えていないことを確かめられない)
fn start_reconnectable(api: &TestApi) -> Client {
    api.switches.set_device(BONDED_SWITCH, BONDED);
    let client = api.start_connected();
    api.switches.set_device(PAIRED_SWITCH, BONDED);
    client
}

/// 断った要求が、接続 (input_epoch) と再接続の対象を変えていないことを確かめるための値
fn connection(client: &Client) -> (Value, Value) {
    let status = client.status();
    (status["input_epoch"].clone(), status["switch_address"].clone())
}

#[test]
fn body_without_a_json_content_type_returns_415() {
    let api = TestApi::new();
    let client = start_reconnectable(&api);
    let before = connection(&client);
    for (path, body) in endpoints() {
        // +json の subtype を受け付けるのは application/ のときだけ
        for headers in [
            &[][..],
            &[("content-type", "text/plain")][..],
            &[("content-type", "text/example+json")][..],
            &[("content-type", "application/json-seq")][..],
        ] {
            // JSON として読めない body も、400 より先に 415 で断る
            for body in [body.to_string(), "{".to_owned()] {
                let reply = client.post_with(path, headers, Body::from(body));
                assert_eq!(reply.status, StatusCode::UNSUPPORTED_MEDIA_TYPE, "{path} {headers:?}");
                assert!(reply.json()["detail"].is_string(), "{path} {headers:?}");
            }
        }
    }
    assert!(api.switches.sent().is_empty());
    assert_eq!(connection(&client), before);
}

#[test]
fn body_that_is_not_valid_json_returns_400() {
    let api = TestApi::new();
    let client = start_reconnectable(&api);
    let before = connection(&client);
    for (path, _) in endpoints() {
        let reply = client.post_with(path, &[("content-type", "application/json")], Body::from("{"));
        assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{path}");
        assert!(reply.json()["detail"].is_string(), "{path}");
    }
    assert!(api.switches.sent().is_empty());
    assert_eq!(connection(&client), before);
}

#[test]
fn json_array_body_returns_422() {
    let api = TestApi::new();
    let client = start_reconnectable(&api);
    let before = connection(&client);
    for (path, _) in endpoints() {
        let reply = client.post_json(path, &json!([]));
        assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY, "{path}");
        assert!(reply.json()["detail"].is_array(), "{path}");
    }
    assert!(api.switches.sent().is_empty());
    assert_eq!(connection(&client), before);
}

#[test]
fn body_with_a_json_media_type_is_accepted() {
    // media type は大文字小文字を区別せず、parameter が付いてもよい (RFC 9110 8.3.1)
    for content_type in ["Application/JSON; charset=utf-8", "application/vnd.example+json"] {
        for (path, body) in endpoints() {
            let api = TestApi::new();
            let client = start_reconnectable(&api);
            let reply = client.post_with(path, &[("content-type", content_type)], Body::from(body.to_string()));
            assert_eq!(reply.status, StatusCode::ACCEPTED, "{path} {content_type}");
        }
    }
}
