//! ボタンとスティックの入力と、入力の列 (README「入力」): /api/press・/api/stick・/api/clear と、input_epoch・409・429・422。

mod support;

use std::collections::BTreeSet;

use axum::body::Body;
use axum::http::StatusCode;
use proptest::prelude::*;
use serde_json::{Value, json};
use support::{
    BONDED, BONDED_SWITCH, BUTTON_INPUTS, PAIRED_SWITCH, RETRY_INTERVAL, STICK_INPUTS, TestApi, executed_steps,
    pressed, released, wait_until, with_connected_api,
};

/// 入力の endpoint と、受け付けられる body
fn inputs() -> [(&'static str, Value); 3] {
    [
        ("/api/press", json!({"buttons": ["a"]})),
        ("/api/stick", json!({"stick": "right", "x": 0, "y": 100})),
        ("/api/macro", json!({"macro": "A 0.1s"})),
    ]
}

fn with_epoch(body: &Value, epoch: &Value) -> Value {
    let mut body = body.clone();
    body["input_epoch"] = epoch.clone();
    body
}

#[test]
fn press_holds_the_buttons_for_the_duration_then_releases_them() {
    let api = TestApi::new();
    let client = api.start_connected();
    let response = client.post_json("/api/press", &json!({"buttons": ["a", "zr"], "duration": 0.25}));
    assert_eq!(response.status, StatusCode::ACCEPTED);
    assert_ne!(response.json()["macro_id"].as_str().expect("an ID"), "");
    let steps = executed_steps(&api.switches.sent());
    assert_eq!(steps[0], pressed(&["A", "ZR"], 0.25));
    assert!(steps.last().expect("a step").0.is_empty());
}

#[test]
fn press_uses_0_1_seconds_by_default() {
    let api = TestApi::new();
    let client = api.start_connected();
    client.post_json("/api/press", &json!({"buttons": ["home"]}));
    assert_eq!(executed_steps(&api.switches.sent())[0], pressed(&["HOME"], 0.1));
}

#[test]
fn stick_tilts_for_the_duration_then_returns() {
    let api = TestApi::new();
    let client = api.start_connected();
    let response = client.post_json(
        "/api/stick",
        &json!({"stick": "left", "x": 100, "y": -50, "duration": 0.5}),
    );
    assert_eq!(response.status, StatusCode::ACCEPTED);
    let steps = executed_steps(&api.switches.sent());
    assert_eq!(steps[0], pressed(&["L_STICK@+100-050"], 0.5));
    assert!(steps.last().expect("a step").0.is_empty());
}

#[test]
fn stick_uses_0_3_seconds_by_default() {
    let api = TestApi::new();
    let client = api.start_connected();
    client.post_json("/api/stick", &json!({"stick": "left", "x": 0, "y": 100}));
    assert_eq!(
        executed_steps(&api.switches.sent())[0],
        pressed(&["L_STICK@+000+100"], 0.3)
    );
}

#[test]
fn input_without_a_connection_returns_409() {
    for (path, body) in inputs() {
        let api = TestApi::new();
        let client = api.start();
        assert_eq!(client.post_json(path, &body).status, StatusCode::CONFLICT, "{path}");
        assert!(api.switches.sent().is_empty());
    }
}

#[test]
fn input_while_waiting_for_the_switch_to_connect_returns_409() {
    for (path, body) in inputs() {
        let api = TestApi::new();
        let client = api.start_with(support::Options {
            switch_address: Some(PAIRED_SWITCH),
            ..support::Options::default()
        });
        wait_until(|| api.switches.created() == vec![None]);
        assert_eq!(client.post_json(path, &body).status, StatusCode::CONFLICT, "{path}");
        assert!(api.switches.sent().is_empty());
    }
}

#[test]
fn input_after_the_controller_stops_returns_409() {
    for (path, body) in inputs() {
        let api = TestApi::new();
        let client = api.start_connected();
        api.switches.crash("cannot create a Bluetooth socket");
        assert_eq!(client.post_json(path, &body).status, StatusCode::CONFLICT, "{path}");
        assert!(api.switches.sent().is_empty());
    }
}

#[test]
fn input_beyond_60_seconds_of_backlog_returns_429_until_the_input_finishes() {
    let api = TestApi::new();
    let client = api.start_connected();
    let long_macro = client.post_json("/api/macro", &json!({"macro": "LOOP 100\n  A 1s"}));
    assert_eq!(long_macro.status, StatusCode::ACCEPTED);
    let pending = client.status()["pending_input_seconds"].as_f64().expect("a number");
    assert!(pending > 100.0, "{pending}");
    let rejected = client.post_json("/api/press", &json!({"buttons": ["b"]}));
    assert_eq!(rejected.status, StatusCode::TOO_MANY_REQUESTS);
    // 見込みが 60 秒分まで減るまでの秒数 (整数に切り上げる)
    let retry_after: f64 = rejected.headers["retry-after"]
        .to_str()
        .expect("text")
        .parse()
        .expect("a number");
    assert!(
        pending - 60.0 <= retry_after && retry_after < pending - 59.0,
        "{retry_after} for {pending}"
    );
    api.switches
        .finish(long_macro.json()["macro_id"].as_str().expect("an ID"));
    assert_eq!(
        client.post_json("/api/press", &json!({"buttons": ["b"]})).status,
        StatusCode::ACCEPTED
    );
}

#[test]
fn waiting_input_is_counted_down_as_it_runs() {
    let api = TestApi::new();
    let client = api.start_connected();
    client.post_json("/api/press", &json!({"buttons": ["a"], "duration": 30}));
    let before = client.status()["pending_input_seconds"].as_f64().expect("a number");
    api.switches.advance(20);
    let after = client.status()["pending_input_seconds"].as_f64().expect("a number");
    // 入力は約 8.3 ms の周期で進むので、経過は周期の単位で数える
    assert!((before - after - 20.0).abs() <= 0.01, "{before} -> {after}");
}

#[test]
fn waiting_input_starts_counting_down_when_the_previous_input_finishes() {
    let api = TestApi::new();
    let client = api.start_connected();
    let first = client.post_json("/api/press", &json!({"buttons": ["a"], "duration": 10}));
    let first_seconds = client.status()["pending_input_seconds"].as_f64().expect("a number");
    client.post_json("/api/press", &json!({"buttons": ["b"], "duration": 10}));
    let second_seconds = client.status()["pending_input_seconds"].as_f64().expect("a number") - first_seconds;
    // 1 つ目は遅れ、送ってから 15 秒後に終わった
    api.switches.advance(15);
    api.switches.finish(first.json()["macro_id"].as_str().expect("an ID"));
    let pending = client.status()["pending_input_seconds"].as_f64().expect("a number");
    assert!((pending - second_seconds).abs() < 1e-9, "{pending} != {second_seconds}");
}

#[test]
fn waiting_input_is_discarded_when_the_connection_is_lost() {
    let api = TestApi::new();
    let client = api.start_connected();
    client.post_json("/api/macro", &json!({"macro": "LOOP 200\n  A 1s"}));
    assert_eq!(
        client.post_json("/api/press", &json!({"buttons": ["b"]})).status,
        StatusCode::TOO_MANY_REQUESTS
    );
    api.switches.crash("the Switch disconnected");
    api.switches.advance(RETRY_INTERVAL);
    wait_until(|| api.switches.created().len() == 2);
    api.switches.connect(PAIRED_SWITCH);
    assert_eq!(client.status()["pending_input_seconds"], 0.0);
    assert_eq!(
        client.post_json("/api/press", &json!({"buttons": ["b"]})).status,
        StatusCode::ACCEPTED
    );
}

#[test]
fn clear_discards_waiting_input_so_that_new_input_is_accepted() {
    let api = TestApi::new();
    let client = api.start_connected();
    client.post_json("/api/press", &json!({"buttons": ["a"], "duration": 60}));
    assert_eq!(client.post("/api/clear").status, StatusCode::ACCEPTED);
    // 残るのは、押している入力を離して待つ行だけ
    assert_eq!(executed_steps(&api.switches.sent()), vec![released(0.05)]);
    assert!(client.status()["pending_input_seconds"].as_f64().expect("a number") < 1.0);
    assert_eq!(
        client.post_json("/api/press", &json!({"buttons": ["b"]})).status,
        StatusCode::ACCEPTED
    );
}

#[test]
fn clear_without_a_connection_does_nothing() {
    let api = TestApi::new();
    let client = api.start();
    assert_eq!(client.post("/api/clear").status, StatusCode::ACCEPTED);
    assert!(api.switches.sent().is_empty());
}

#[test]
fn input_with_the_current_input_epoch_is_accepted() {
    for (path, body) in inputs() {
        let api = TestApi::new();
        let client = api.start_connected();
        let epoch = client.status()["input_epoch"].clone();
        assert_eq!(
            client.post_json(path, &with_epoch(&body, &epoch)).status,
            StatusCode::ACCEPTED,
            "{path}"
        );
        assert_eq!(api.switches.sent().len(), 1);
    }
}

#[test]
fn input_made_before_clear_returns_409_and_is_not_sent() {
    for (path, body) in inputs() {
        let api = TestApi::new();
        let client = api.start_connected();
        let before = client.status()["input_epoch"].clone();
        let after = client.post("/api/clear").json()["input_epoch"].clone();
        assert!(!after.is_null() && after != before);
        assert_eq!(client.status()["input_epoch"], after);
        let sent_before = api.switches.sent().len();
        assert_eq!(
            client.post_json(path, &with_epoch(&body, &before)).status,
            StatusCode::CONFLICT,
            "{path}"
        );
        assert_eq!(api.switches.sent().len(), sent_before);
        assert_eq!(
            client.post_json(path, &with_epoch(&body, &after)).status,
            StatusCode::ACCEPTED,
            "{path}"
        );
    }
}

#[test]
fn input_made_before_the_switch_reconnects_returns_409() {
    let api = TestApi::new();
    let client = api.start_connected();
    let before = client.status()["input_epoch"].clone();
    api.switches.lose_connection();
    api.switches.advance(RETRY_INTERVAL);
    wait_until(|| client.status()["state"] == "connecting");
    api.switches.connect(PAIRED_SWITCH);
    wait_until(|| client.status()["state"] == "connected");
    let after = client.status()["input_epoch"].clone();
    let response = client.post_json("/api/press", &json!({"buttons": ["a"], "input_epoch": before}));
    assert!(!after.is_null() && after != before);
    assert_eq!(response.status, StatusCode::CONFLICT);
    assert!(api.switches.sent().is_empty());
}

#[test]
fn input_made_before_api_reconnect_returns_409() {
    let api = TestApi::new();
    api.switches.set_device(BONDED_SWITCH, BONDED);
    let client = api.start();
    client.post("/api/pair");
    api.switches.connect(BONDED_SWITCH);
    wait_until(|| client.status()["state"] == "connected");
    let before = client.status()["input_epoch"].clone();
    client.post("/api/reconnect");
    api.switches.connect(BONDED_SWITCH);
    wait_until(|| client.status()["state"] == "connected");
    let response = client.post_json("/api/press", &json!({"buttons": ["a"], "input_epoch": before}));
    let after = client.status()["input_epoch"].clone();
    assert_eq!(response.status, StatusCode::CONFLICT);
    assert!(!after.is_null() && after != before);
    assert!(api.switches.sent().is_empty());
}

#[test]
fn input_made_before_the_api_restarts_returns_409() {
    let api = TestApi::new();
    let before = {
        let client = api.start();
        client.post("/api/pair");
        api.switches.connect(PAIRED_SWITCH);
        wait_until(|| client.status()["state"] == "connected");
        client.status()["input_epoch"].clone()
    };
    let client = api.start();
    // 本体からの再接続を待ち受け直し、本体が接続してくる
    wait_until(|| client.status()["state"] == "connecting");
    api.switches.connect(PAIRED_SWITCH);
    wait_until(|| client.status()["state"] == "connected");
    let response = client.post_json("/api/press", &json!({"buttons": ["a"], "input_epoch": before}));
    assert_eq!(response.status, StatusCode::CONFLICT);
    assert!(api.switches.sent().is_empty());
}

#[test]
fn clear_sent_again_with_the_same_input_epoch_returns_409_and_keeps_later_input() {
    let api = TestApi::new();
    let client = api.start_connected();
    let before = client.status()["input_epoch"].clone();
    let cleared = client.post_json("/api/clear", &json!({"input_epoch": before}));
    assert_eq!(cleared.status, StatusCode::ACCEPTED);
    let after = cleared.json()["input_epoch"].clone();
    assert!(!after.is_null() && after != before);
    let later = client.post_json("/api/macro", &json!({"macro": "LOOP 30\n  A 1s", "input_epoch": after}));
    assert_eq!(later.status, StatusCode::ACCEPTED);
    let waiting = client.status()["pending_input_seconds"].as_f64().expect("a number");
    assert!(waiting > 1.0);
    let again = client.post_json("/api/clear", &json!({"input_epoch": before}));
    assert_eq!(again.status, StatusCode::CONFLICT);
    let pending = client.status()["pending_input_seconds"].as_f64().expect("a number");
    assert!((pending - waiting).abs() <= 1.0);
    assert_eq!(client.status()["input_epoch"], after);
}

#[test]
fn input_epoch_is_null_without_a_connection() {
    let api = TestApi::new();
    let client = api.start();
    assert_eq!(client.status()["input_epoch"], json!(null));
    assert_eq!(client.post("/api/clear").json(), json!({"input_epoch": null}));
    let stale = client.post_json("/api/clear", &json!({"input_epoch": "read-before"}));
    assert_eq!(stale.status, StatusCode::CONFLICT);
}

#[test]
fn invalid_press_returns_422() {
    let api = TestApi::new();
    let client = api.start_connected();
    for body in [
        json!({"buttons": []}),
        json!({"buttons": ["start"]}),
        json!({"buttons": ["a"], "duration": 0}),
        json!({"buttons": ["a"], "duration": 60.001}),
        json!({"buttons": ["a"], "input_epoch": null}),
    ] {
        let sent_before = api.switches.sent().len();
        assert_eq!(
            client.post_json("/api/press", &body).status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{body}"
        );
        assert_eq!(api.switches.sent().len(), sent_before);
    }
}

#[test]
fn invalid_stick_returns_422() {
    let api = TestApi::new();
    let client = api.start_connected();
    for body in [
        json!({"stick": "left", "x": 101, "y": 0}),
        json!({"stick": "left", "x": 0, "y": -101}),
        json!({"stick": "middle", "x": 0, "y": 0}),
    ] {
        assert_eq!(
            client.post_json("/api/stick", &body).status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{body}"
        );
    }
}

#[test]
fn invalid_input_is_not_echoed_in_the_error() {
    let api = TestApi::new();
    let client = api.start_connected();
    let secret = "x".repeat(1000);
    for (body, status) in [
        (
            format!(r#"{{"buttons": ["a"], "duration": NaN, "input_epoch": "{secret}"}}"#),
            StatusCode::BAD_REQUEST,
        ),
        (
            format!(r#"{{"buttons": ["{secret}"]}}"#),
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        (
            format!(r#"{{"buttons": ["a"], "duration": "{secret}"}}"#),
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
    ] {
        let response = client.post_with("/api/press", &[("content-type", "application/json")], Body::from(body));
        assert_eq!(response.status, status);
        let detail = response.json()["detail"].clone();
        if status == StatusCode::BAD_REQUEST {
            assert!(detail.is_string());
        } else {
            assert!(
                detail
                    .as_array()
                    .expect("a list")
                    .iter()
                    .all(|error| error.get("input").is_none())
            );
        }
        assert!(!detail.to_string().contains(&secret));
    }
}

fn button_name(index: usize) -> &'static str {
    BUTTON_INPUTS[index].0
}

fn macro_names(buttons: &[usize]) -> BTreeSet<String> {
    buttons.iter().map(|index| BUTTON_INPUTS[*index].1.to_owned()).collect()
}

/// 押す・倒す秒数として受け付ける値 (0 より大きく 60 以下)
fn durations() -> impl Strategy<Value = f64> {
    prop_oneof![
        Just(60.0),
        Just(f64::MIN_POSITIVE),
        (f64::EPSILON..=60.0f64),
        (0.0..=60.0f64).prop_filter("greater than 0", |seconds| *seconds > 0.0),
    ]
}

/// 押す・倒す秒数として受け付けない値
fn invalid_durations() -> impl Strategy<Value = f64> {
    prop_oneof![
        Just(0.0),
        Just(-0.0),
        Just(60.000_000_000_000_01),
        (-1e300..=0.0f64),
        (60.0..1e300f64).prop_filter("over 60", |seconds| *seconds > 60.0),
    ]
}

/// スティックの値として受け付けない整数 (-100〜100 の外)
fn beyond_100() -> impl Strategy<Value = i64> {
    prop_oneof![101..=i64::MAX, i64::MIN..=-101, Just(101), Just(-101)]
}

fn buttons() -> impl Strategy<Value = Vec<usize>> {
    prop::collection::vec(0..BUTTON_INPUTS.len(), 1..24)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(100))]

    #[test]
    fn press_holds_any_buttons_for_any_duration_up_to_60_seconds(buttons in buttons(), duration in durations()) {
        let names: Vec<&str> = buttons.iter().map(|index| button_name(*index)).collect();
        let steps = with_connected_api(|client, switches| {
            let response = client.post_json("/api/press", &json!({"buttons": names, "duration": duration}));
            assert_eq!(response.status, StatusCode::ACCEPTED);
            executed_steps(&switches.sent())
        });
        prop_assert_eq!(&steps[0], &(macro_names(&buttons), duration));
        // 押した後は離し、ほかの入力を入れない。離している行の数と秒数は README が定めない
        prop_assert!(steps.len() > 1 && steps[1..].iter().all(|(inputs, _)| inputs.is_empty()));
    }

    #[test]
    fn press_for_a_duration_out_of_range_returns_422(buttons in buttons(), duration in invalid_durations()) {
        let names: Vec<&str> = buttons.iter().map(|index| button_name(*index)).collect();
        with_connected_api(|client, switches| {
            let response = client.post_json("/api/press", &json!({"buttons": names, "duration": duration}));
            assert_eq!(response.status, StatusCode::UNPROCESSABLE_ENTITY);
            assert!(switches.sent().is_empty());
        });
    }

    #[test]
    fn press_with_an_unknown_button_returns_422(
        buttons in prop::collection::vec(".{0,10}", 1..5).prop_filter(
            "contains a name that is not a button",
            |buttons| buttons.iter().any(|name| BUTTON_INPUTS.iter().all(|(button, _)| button != name)),
        ),
    ) {
        with_connected_api(|client, switches| {
            assert_eq!(client.post_json("/api/press", &json!({"buttons": buttons})).status, StatusCode::UNPROCESSABLE_ENTITY);
            assert!(switches.sent().is_empty());
        });
    }

    #[test]
    fn stick_tilts_to_any_position_for_any_duration_up_to_60_seconds(
        stick in 0..STICK_INPUTS.len(),
        x in -100i8..=100,
        y in -100i8..=100,
        duration in durations(),
    ) {
        let (name, macro_name) = STICK_INPUTS[stick];
        let steps = with_connected_api(|client, switches| {
            let response = client.post_json("/api/stick", &json!({"stick": name, "x": x, "y": y, "duration": duration}));
            assert_eq!(response.status, StatusCode::ACCEPTED);
            executed_steps(&switches.sent())
        });
        let tilted = BTreeSet::from([format!("{macro_name}@{x:+04}{y:+04}")]);
        prop_assert_eq!(&steps[0], &(tilted, duration));
        prop_assert!(steps.len() > 1 && steps[1..].iter().all(|(inputs, _)| inputs.is_empty()));
    }

    #[test]
    fn stick_beyond_100_returns_422(
        stick in 0..STICK_INPUTS.len(),
        position in prop_oneof![
            (beyond_100(), any::<i64>()),
            (any::<i64>(), beyond_100()),
        ],
    ) {
        let (x, y) = position;
        with_connected_api(|client, switches| {
            let body = json!({"stick": STICK_INPUTS[stick].0, "x": x, "y": y});
            assert_eq!(client.post_json("/api/stick", &body).status, StatusCode::UNPROCESSABLE_ENTITY);
            assert!(switches.sent().is_empty());
        });
    }

    #[test]
    fn stick_for_a_duration_out_of_range_returns_422(
        stick in 0..STICK_INPUTS.len(),
        x in -100i8..=100,
        y in -100i8..=100,
        duration in invalid_durations(),
    ) {
        with_connected_api(|client, switches| {
            let body = json!({"stick": STICK_INPUTS[stick].0, "x": x, "y": y, "duration": duration});
            assert_eq!(client.post_json("/api/stick", &body).status, StatusCode::UNPROCESSABLE_ENTITY);
            assert!(switches.sent().is_empty());
        });
    }
}
