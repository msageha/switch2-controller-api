//! Prometheus のメトリクス (README「メトリクス」): 接続の状態と、再接続の試行・アダプタのリセット・失敗の回数。

mod support;

use std::collections::BTreeMap;

use axum::http::StatusCode;
use support::{
    BONDED, BONDED_SWITCH, Client, OTHER_SWITCH, Options, TestApi, pair_with_switch_2, wait_for_one_check, wait_until,
};

const ADAPTER_RESETS: &str = "switch2_controller_adapter_resets_total";
const CRASHES: &str = "switch2_controller_crashes_total";
const ADAPTER_UNAVAILABLE: &str = "switch2_controller_adapter_unavailable_total";

/// `/api/metrics` の値。key は、text format に書かれたままの、メトリクスの名前と label。
fn samples(client: &Client) -> BTreeMap<String, u64> {
    let reply = client.get("/api/metrics");
    assert_eq!(reply.status, StatusCode::OK);
    let body = std::str::from_utf8(&reply.body).expect("the body is UTF-8");
    let mut samples = BTreeMap::new();
    for line in body.lines().filter(|line| !line.starts_with('#')) {
        let (series, value) = line.rsplit_once(' ').expect("a sample has a value");
        let value = value.parse().expect("the value is an integer");
        assert!(
            samples.insert(series.to_owned(), value).is_none(),
            "{series} is repeated"
        );
    }
    samples
}

/// `label` が値ごとに series を持つメトリクス `name` の、0 でない値。
fn nonzero(client: &Client, name: &str, label: &str) -> BTreeMap<String, u64> {
    samples(client)
        .into_iter()
        .filter(|(_, value)| *value != 0)
        .filter_map(|(series, value)| {
            let labels = series.strip_prefix(name)?;
            let label_value = labels.strip_prefix(&format!("{{{label}=\""))?.strip_suffix("\"}")?;
            Some((label_value.to_owned(), value))
        })
        .collect()
}

/// こちらからの再接続の試行の、1 回以上あった結果と数。
fn attempts(client: &Client) -> BTreeMap<String, u64> {
    nonzero(client, "switch2_controller_reconnect_attempts_total", "result")
}

fn counts(expected: &[(&str, u64)]) -> BTreeMap<String, u64> {
    expected
        .iter()
        .map(|(name, count)| ((*name).to_owned(), *count))
        .collect()
}

/// link key のある Switch を対象にして API を起動し、こちらからの再接続の試行が始まるまで待つ。
fn start_reconnecting(api: &TestApi) -> Client {
    api.switches.set_device(BONDED_SWITCH, BONDED);
    let client = api.start_with(Options {
        switch_address: Some(BONDED_SWITCH),
        ..Options::default()
    });
    wait_until(|| client.status()["state"] == "reconnecting");
    assert_eq!(attempts(&client), counts(&[]));
    client
}

#[test]
fn every_series_is_returned_in_the_text_format_before_anything_is_counted() {
    let api = TestApi::new();
    let client = api.start();
    let expected = [
        ("switch2_controller_state{state=\"disconnected\"}", 1),
        ("switch2_controller_state{state=\"initializing\"}", 0),
        ("switch2_controller_state{state=\"connecting\"}", 0),
        ("switch2_controller_state{state=\"reconnecting\"}", 0),
        ("switch2_controller_state{state=\"connected\"}", 0),
        ("switch2_controller_state{state=\"crashed\"}", 0),
        ("switch2_controller_mode{mode=\"reconnect\"}", 1),
        ("switch2_controller_mode{mode=\"pairing\"}", 0),
        ("switch2_controller_mode{mode=\"stopped\"}", 0),
        ("switch2_controller_reconnect_attempts_total{result=\"connected\"}", 0),
        ("switch2_controller_reconnect_attempts_total{result=\"dropped\"}", 0),
        (
            "switch2_controller_reconnect_attempts_total{result=\"not_accepted\"}",
            0,
        ),
        ("switch2_controller_reconnect_attempts_total{result=\"timed_out\"}", 0),
        ("switch2_controller_reconnect_attempts_total{result=\"crashed\"}", 0),
        ("switch2_controller_reconnect_attempts_total{result=\"stopped\"}", 0),
        (ADAPTER_RESETS, 0),
        (CRASHES, 0),
        (ADAPTER_UNAVAILABLE, 0),
    ];
    assert_eq!(samples(&client), counts(&expected));

    let reply = client.get("/api/metrics");
    assert_eq!(
        reply.headers["content-type"],
        "text/plain; version=0.0.4; charset=utf-8"
    );
    let body = std::str::from_utf8(&reply.body).expect("the body is UTF-8");
    for (name, kind) in [
        ("switch2_controller_state", "gauge"),
        ("switch2_controller_mode", "gauge"),
        ("switch2_controller_reconnect_attempts_total", "counter"),
        (ADAPTER_RESETS, "counter"),
        (CRASHES, "counter"),
        (ADAPTER_UNAVAILABLE, "counter"),
    ] {
        let kind = format!("# TYPE {name} {kind}");
        assert!(body.lines().any(|line| line == kind), "{kind}");
    }
}

#[test]
fn state_and_mode_follow_the_connection() {
    let api = TestApi::new();
    let client = api.start();
    let connection = || {
        (
            nonzero(&client, "switch2_controller_state", "state"),
            nonzero(&client, "switch2_controller_mode", "mode"),
        )
    };
    client.post("/api/pair");
    assert_eq!(connection(), (counts(&[("connecting", 1)]), counts(&[("pairing", 1)])));
    api.switches.connect(OTHER_SWITCH);
    assert_eq!(connection(), (counts(&[("connected", 1)]), counts(&[("reconnect", 1)])));
    client.post("/api/disconnect");
    assert_eq!(
        connection(),
        (counts(&[("disconnected", 1)]), counts(&[("stopped", 1)]))
    );
}

#[test]
fn metrics_are_returned_without_asking_bluetoothd() {
    let api = TestApi::new();
    let client = api.start();
    pair_with_switch_2(&client, &api.switches);
    let queries = api.switches.queries();
    samples(&client);
    assert_eq!(api.switches.queries(), queries);
}

#[test]
fn metrics_requested_with_a_name_not_allowed_are_rejected() {
    let api = TestApi::new();
    let client = api.start();
    let reply = client.get_with("/api/metrics", &[("host", "attacker.example")]);
    assert_eq!(reply.status, StatusCode::BAD_REQUEST);
}

#[test]
fn reconnect_that_connects_is_counted_once_as_connected() {
    let api = TestApi::new();
    let client = start_reconnecting(&api);
    api.switches.connect(BONDED_SWITCH);
    assert_eq!(attempts(&client), counts(&[("connected", 1)]));
    api.switches.lose_connection();
    client.post("/api/disconnect");
    assert_eq!(attempts(&client), counts(&[("connected", 1)]));
}

#[test]
fn reconnect_that_connects_and_is_lost_at_once_is_counted_as_connected() {
    let api = TestApi::new();
    let client = start_reconnecting(&api);
    api.switches.connect(BONDED_SWITCH);
    api.switches.lose_connection();
    assert_eq!(attempts(&client), counts(&[("connected", 1)]));
}

#[test]
fn reconnect_that_connects_while_being_stopped_is_counted_as_connected() {
    let api = TestApi::new();
    let client = start_reconnecting(&api);
    api.switches.connect_while_next_stopping(BONDED_SWITCH);
    client.post("/api/disconnect");
    assert_eq!(attempts(&client), counts(&[("connected", 1)]));
}

#[test]
fn reconnect_that_the_switch_accepted_before_failing_is_counted_as_dropped() {
    let api = TestApi::new();
    let client = start_reconnecting(&api);
    api.switches.listen_after_switch_accepts();
    assert_eq!(attempts(&client), counts(&[("dropped", 1)]));
}

#[test]
fn reconnect_that_the_switch_does_not_accept_is_counted_as_not_accepted() {
    let api = TestApi::new();
    let client = start_reconnecting(&api);
    api.switches.listen();
    assert_eq!(attempts(&client), counts(&[("not_accepted", 1)]));
}

#[test]
fn switch_connecting_by_itself_after_a_failed_reconnect_does_not_change_the_result() {
    let api = TestApi::new();
    let client = start_reconnecting(&api);
    // API が失敗を見る前に、本体から接続してくる
    api.switches.listen();
    api.switches.connect(BONDED_SWITCH);
    assert_eq!(client.status()["state"], "connected");
    assert_eq!(attempts(&client), counts(&[("not_accepted", 1)]));
}

#[test]
fn reconnect_without_a_result_for_90_seconds_is_counted_as_timed_out() {
    let api = TestApi::new();
    let client = start_reconnecting(&api);
    wait_for_one_check(&api.systemd);
    api.switches.advance(89);
    wait_for_one_check(&api.systemd);
    assert_eq!(attempts(&client), counts(&[]));
    api.switches.advance(1);
    wait_until(|| api.switches.created().len() == 2);
    assert_eq!(attempts(&client), counts(&[("timed_out", 1)]));
}

#[test]
fn reconnect_whose_controller_fails_is_counted_as_crashed_and_as_a_crash() {
    let api = TestApi::new();
    let client = start_reconnecting(&api);
    api.switches.crash("the adapter does not answer");
    // 同じ失敗を何度見ても 1 回と数える
    for _ in 0..2 {
        assert_eq!(attempts(&client), counts(&[("crashed", 1)]));
        assert_eq!(samples(&client)[CRASHES], 1);
    }
    client.post("/api/reconnect");
    api.switches.crash("the adapter does not answer");
    assert_eq!(attempts(&client), counts(&[("crashed", 2)]));
    assert_eq!(samples(&client)[CRASHES], 2);
}

#[test]
fn controller_that_fails_after_connecting_is_counted_only_as_a_crash() {
    let api = TestApi::new();
    let client = start_reconnecting(&api);
    api.switches.connect(BONDED_SWITCH);
    api.switches.crash("the connection failed");
    assert_eq!(attempts(&client), counts(&[("connected", 1)]));
    assert_eq!(samples(&client)[CRASHES], 1);
}

#[test]
fn reconnect_interrupted_by_disconnect_is_counted_as_stopped() {
    let api = TestApi::new();
    let client = start_reconnecting(&api);
    client.post("/api/disconnect");
    assert_eq!(attempts(&client), counts(&[("stopped", 1)]));
}

#[test]
fn adapter_reset_is_counted_and_stops_the_reconnect_in_progress() {
    let api = TestApi::new();
    let client = start_reconnecting(&api);
    wait_for_one_check(&api.systemd);
    api.switches.advance(10 * 60);
    wait_until(|| samples(&client)[ADAPTER_RESETS] == 1);
    assert_eq!(attempts(&client), counts(&[("stopped", 1)]));
}

#[test]
fn adapter_reset_that_fails_is_counted() {
    let api = TestApi::new();
    api.switches.set_adapter_reset_fails(true);
    let client = start_reconnecting(&api);
    wait_for_one_check(&api.systemd);
    api.switches.advance(10 * 60);
    wait_until(|| client.status()["error"].is_string());
    assert_eq!(samples(&client)[ADAPTER_RESETS], 1);
}

#[test]
fn adapter_that_cannot_be_reset_is_not_counted_as_a_reset() {
    let api = TestApi::new();
    api.switches.set_adapter_resettable(false);
    let client = start_reconnecting(&api);
    wait_for_one_check(&api.systemd);
    api.switches.advance(10 * 60);
    wait_until(|| client.status()["error"].is_string());
    assert_eq!(samples(&client)[ADAPTER_RESETS], 0);
}

#[test]
fn waiting_for_a_switch_to_connect_is_not_counted_as_a_reconnect() {
    let api = TestApi::new();
    let client = api.start_connected();
    client.post("/api/disconnect");
    assert_eq!(attempts(&client), counts(&[]));
}

#[test]
fn reconnect_that_cannot_create_the_controller_is_not_counted() {
    let api = TestApi::new();
    api.switches.set_device(BONDED_SWITCH, BONDED);
    api.switches.set_adapter_available(false);
    let client = api.start_with(Options {
        switch_address: Some(BONDED_SWITCH),
        ..Options::default()
    });
    wait_until(|| client.status()["error"].is_string());
    assert_eq!(client.status()["state"], "disconnected");
    assert_eq!(attempts(&client), counts(&[]));
}
