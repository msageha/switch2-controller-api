//! Switch との接続 (README「接続」): ペアリング・再接続・切断・接続状態と、API が起動し直したときの再接続の対象。

mod support;

use std::time::Instant;

use axum::http::StatusCode;
use serde_json::json;
use support::{
    ADAPTER_ADDRESS, ADAPTER_NOT_RESETTABLE, BONDED, BONDED_SWITCH, FakeSystemd, OTHER_SWITCH, Options, PAIRED_SWITCH,
    RETRY_INTERVAL, Switches, TestApi, wait_for_one_check, wait_until,
};

/// handshake が期限までに終わらなかったときに、session が残す理由
const HANDSHAKE_TIMED_OUT: &str = "the Switch connected, but the connection did not finish within 60s";

fn with_target(address: &'static str) -> Options {
    Options {
        switch_address: Some(address),
        ..Options::default()
    }
}

fn created(addresses: &[Option<&str>]) -> Vec<Option<String>> {
    addresses.iter().map(|address| address.map(str::to_owned)).collect()
}

#[test]
fn api_without_a_target_does_not_connect_until_paired() {
    let api = TestApi::new();
    let client = api.start();
    wait_for_one_check(&api.systemd);
    let body = client.status();
    assert_eq!(body["state"], "disconnected");
    assert_eq!(body["mode"], "reconnect");
    assert_eq!(body["switch_address"], json!(null));
    assert_eq!(api.switches.created(), created(&[]));
}

#[test]
fn pairing_makes_the_connected_switch_the_target() {
    let api = TestApi::new();
    let client = api.start();
    let response = client.post("/api/pair");
    assert_eq!(response.status, StatusCode::ACCEPTED);
    assert_eq!(response.json()["mode"], "pairing");
    api.switches.connect(OTHER_SWITCH);
    wait_until(|| client.status()["switch_address"] == OTHER_SWITCH);
    let body = client.status();
    assert_eq!(body["state"], "connected");
    assert_eq!(body["mode"], "reconnect");
    assert_eq!(body["player"], 1);
    assert_eq!(api.switches.created(), created(&[None]));
}

#[test]
fn pairing_the_current_target_again_returns_to_reconnect() {
    let api = TestApi::new();
    let client = api.start_with(with_target(PAIRED_SWITCH));
    wait_until(|| api.switches.created() == created(&[None]));
    client.post("/api/pair");
    api.switches.connect(PAIRED_SWITCH);
    wait_until(|| client.status()["mode"] == "reconnect");
    let body = client.status();
    assert_eq!(body["state"], "connected");
    assert_eq!(body["switch_address"], PAIRED_SWITCH);
}

#[test]
fn pairing_reports_why_the_controller_failed_while_being_created() {
    let error = "cannot create a Bluetooth socket: Address family not supported by protocol (os error 97)";
    let api = TestApi::new();
    let client = api.start();
    api.switches.next_controller_fails(error);
    let response = client.post("/api/pair");
    assert_eq!(response.status, StatusCode::ACCEPTED);
    assert_eq!(response.json()["state"], "crashed");
    assert_eq!(response.json()["error"], error);
}

#[test]
fn requests_while_bluetoothd_does_not_answer_end_within_seconds() {
    let api = TestApi::new();
    let client = api.start();
    api.switches.set_bluetoothd_hangs(true);
    let started = Instant::now();
    let pair = client.post("/api/pair");
    let body = client.status();
    let elapsed = started.elapsed();
    assert_eq!(pair.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["bluetooth"], json!(null));
    assert!(elapsed.as_secs() < 10, "took {elapsed:?}");
}

#[test]
fn pairing_keeps_the_previous_target_until_a_switch_connects() {
    let api = TestApi::new();
    let client = api.start_with(with_target(PAIRED_SWITCH));
    wait_until(|| api.switches.created() == created(&[None]));
    client.post("/api/pair");
    let body = client.status();
    assert_eq!(body["mode"], "pairing");
    assert_eq!(body["switch_address"], PAIRED_SWITCH);
}

#[test]
fn pairing_listener_that_stops_is_created_again() {
    let api = TestApi::new();
    let client = api.start();
    client.post("/api/pair");
    api.switches.crash(HANDSHAKE_TIMED_OUT);
    wait_until(|| client.status()["error"] == HANDSHAKE_TIMED_OUT);
    assert_eq!(client.status()["state"], "crashed");
    api.switches.advance(RETRY_INTERVAL);
    wait_until(|| api.switches.created().len() == 2);
    let body = client.status();
    assert_eq!(api.switches.created(), created(&[None, None]));
    assert_eq!(body["state"], "connecting");
    assert_eq!(body["mode"], "pairing");
}

#[test]
fn pairing_listener_is_kept_while_waiting() {
    let api = TestApi::new();
    let client = api.start();
    client.post("/api/pair");
    api.switches.advance(RETRY_INTERVAL);
    wait_for_one_check(&api.systemd);
    assert_eq!(api.switches.created(), created(&[None]));
}

fn assert_pairing_without_bluetooth_returns_503_and_is_tried_again(make_unavailable: fn(&Switches, bool)) {
    let api = TestApi::new();
    make_unavailable(&api.switches, false);
    let client = api.start();
    let response = client.post("/api/pair");
    assert_eq!(response.status, StatusCode::SERVICE_UNAVAILABLE);
    make_unavailable(&api.switches, true);
    api.switches.advance(RETRY_INTERVAL);
    wait_until(|| api.switches.created() == created(&[None]));
    assert_eq!(client.status()["mode"], "pairing");
}

#[test]
fn pairing_without_an_adapter_returns_503_and_is_tried_again() {
    assert_pairing_without_bluetooth_returns_503_and_is_tried_again(Switches::set_adapter_available);
}

#[test]
fn pairing_while_bluetoothd_is_not_running_returns_503_and_is_tried_again() {
    assert_pairing_without_bluetooth_returns_503_and_is_tried_again(Switches::set_bluetoothd_available);
}

#[test]
fn reconnect_without_a_target_returns_409() {
    let api = TestApi::new();
    let client = api.start();
    assert_eq!(client.post("/api/reconnect").status, StatusCode::CONFLICT);
}

#[test]
fn reconnect_with_an_invalid_address_returns_422() {
    let api = TestApi::new();
    let client = api.start();
    let response = client.post_json("/api/reconnect", &json!({"switch_address": "AA:BB:CC:DD:EE"}));
    assert_eq!(response.status, StatusCode::UNPROCESSABLE_ENTITY);
}

#[test]
fn reconnect_to_a_switch_without_link_key_waits_for_it_to_connect() {
    let api = TestApi::new();
    let client = api.start();
    let response = client.post_json("/api/reconnect", &json!({"switch_address": PAIRED_SWITCH}));
    assert_eq!(response.status, StatusCode::ACCEPTED);
    assert_eq!(response.json()["mode"], "reconnect");
    assert_eq!(response.json()["switch_address"], PAIRED_SWITCH);
    assert_eq!(api.switches.created(), created(&[None]));
}

#[test]
fn reconnect_to_a_bonded_switch_connects_to_it() {
    let api = TestApi::new();
    api.switches.set_device(BONDED_SWITCH, BONDED);
    let client = api.start();
    let response = client.post_json("/api/reconnect", &json!({"switch_address": BONDED_SWITCH}));
    assert_eq!(response.status, StatusCode::ACCEPTED);
    assert_eq!(api.switches.created(), created(&[Some(BONDED_SWITCH)]));
}

#[test]
fn reconnect_returns_when_the_switch_connects_before_reconnecting_is_seen() {
    let api = TestApi::new();
    api.switches.set_device(BONDED_SWITCH, BONDED);
    let client = api.start();
    api.switches.next_controller_connects_while_initializing();
    let response = client.post_json("/api/reconnect", &json!({"switch_address": BONDED_SWITCH}));
    assert_eq!(response.status, StatusCode::ACCEPTED);
    assert_eq!(response.json()["state"], "connected");
}

#[test]
fn reconnect_while_connected_to_a_switch_without_link_key_returns_409() {
    let api = TestApi::new();
    let client = api.start_connected();
    let response = client.post("/api/reconnect");
    assert_eq!(response.status, StatusCode::CONFLICT);
    assert_eq!(client.status()["state"], "connected");
    assert_eq!(api.switches.created(), created(&[None]));
}

#[test]
fn reconnect_while_connected_to_a_bonded_switch_connects_again() {
    let api = TestApi::new();
    api.switches.set_device(BONDED_SWITCH, BONDED);
    let client = api.start();
    client.post("/api/pair");
    api.switches.connect(BONDED_SWITCH);
    wait_until(|| client.status()["switch_address"] == BONDED_SWITCH);
    let response = client.post("/api/reconnect");
    assert_eq!(response.status, StatusCode::ACCEPTED);
    assert_eq!(api.switches.created(), created(&[None, Some(BONDED_SWITCH)]));
}

/// `target` を対象にして controller を作ってから、ペアリングを待ち受ける API。
fn start_pairing_after_targeting(api: &TestApi, target: &'static str) -> support::Client {
    let client = api.start_with(with_target(target));
    wait_until(|| api.switches.created().len() == 1);
    assert_eq!(client.post("/api/pair").status, StatusCode::ACCEPTED);
    client
}

#[test]
fn reconnect_without_address_targets_the_switch_that_pairs_while_the_link_key_is_queried() {
    let api = TestApi::new();
    api.switches.set_device(BONDED_SWITCH, BONDED);
    let client = start_pairing_after_targeting(&api, OTHER_SWITCH);
    api.switches.connect_during_next_query(BONDED_SWITCH);
    let response = client.post("/api/reconnect");
    assert_eq!(response.status, StatusCode::ACCEPTED);
    assert_eq!(response.json()["switch_address"], BONDED_SWITCH);
    assert_eq!(response.json()["mode"], "reconnect");
    assert_eq!(api.switches.created(), created(&[None, None, Some(BONDED_SWITCH)]));
}

#[test]
fn reconnect_without_address_keeps_the_switch_that_paired_when_the_link_key_query_fails() {
    let api = TestApi::new();
    let client = start_pairing_after_targeting(&api, OTHER_SWITCH);
    api.switches.set_bluetoothd_available(false);
    api.switches.connect_during_next_query(PAIRED_SWITCH);
    let response = client.post("/api/reconnect");
    assert_eq!(response.status, StatusCode::SERVICE_UNAVAILABLE);
    let body = client.status();
    assert_eq!(body["switch_address"], PAIRED_SWITCH);
    assert_eq!(body["mode"], "reconnect");
    assert_eq!(body["state"], "connected");
}

#[test]
fn reconnect_without_address_asks_again_when_the_same_switch_pairs_while_the_failing_link_key_query_runs() {
    let api = TestApi::new();
    api.switches.set_device(BONDED_SWITCH, BONDED);
    let client = start_pairing_after_targeting(&api, BONDED_SWITCH);
    // 同じ Switch と再ペアリングすると link key だけが替わりうるので、対象が同じでも問い合わせ直す
    api.switches.fail_next_query();
    api.switches.connect_during_next_query(BONDED_SWITCH);
    let response = client.post("/api/reconnect");
    assert_eq!(response.status, StatusCode::ACCEPTED);
    assert_eq!(response.json()["switch_address"], BONDED_SWITCH);
    assert_eq!(
        api.switches.created(),
        created(&[Some(BONDED_SWITCH), None, Some(BONDED_SWITCH)])
    );
}

#[test]
fn reconnect_without_address_reconnects_soon_to_the_switch_that_pairs_while_pairing_stops() {
    let api = TestApi::new();
    api.switches.set_device(BONDED_SWITCH, BONDED);
    let client = start_pairing_after_targeting(&api, OTHER_SWITCH);
    api.switches.connect_while_next_stopping(BONDED_SWITCH);
    let response = client.post("/api/reconnect");
    assert_eq!(response.status, StatusCode::ACCEPTED);
    assert_eq!(response.json()["switch_address"], BONDED_SWITCH);
    assert_eq!(response.json()["mode"], "reconnect");
    // RETRY_INTERVAL を待たずに (時計を進めずに)、見張りがペアリングした Switch へ接続し直す
    wait_until(|| api.switches.created() == created(&[None, None, Some(BONDED_SWITCH)]));
}

#[test]
fn reconnect_without_address_accepts_the_switch_that_pairs_while_pairing_stops_even_if_bluetoothd_then_fails() {
    let api = TestApi::new();
    api.switches.set_device(BONDED_SWITCH, BONDED);
    let client = start_pairing_after_targeting(&api, OTHER_SWITCH);
    api.switches.connect_while_next_stopping(BONDED_SWITCH);
    api.switches.stop_bluetoothd_after_next_stopping();
    // 待ち受けを止めて接続を切った後は、問い合わせ直して失敗で断らない
    let response = client.post("/api/reconnect");
    assert_eq!(response.status, StatusCode::ACCEPTED);
    assert_eq!(response.json()["switch_address"], BONDED_SWITCH);
    assert_eq!(response.json()["mode"], "reconnect");
    // bluetoothd が答えないので見張りは controller を作れず、状態は作っている途中 (initializing) のまま残らない
    wait_until(|| client.status()["state"] == "disconnected");
}

#[test]
fn reconnect_when_bluetoothd_does_not_answer_returns_503_and_keeps_the_target() {
    let api = TestApi::new();
    let client = api.start_with(with_target(PAIRED_SWITCH));
    wait_until(|| api.switches.created() == created(&[None]));
    api.switches.set_bluetoothd_available(false);
    let response = client.post_json("/api/reconnect", &json!({"switch_address": OTHER_SWITCH}));
    let body = client.status();
    assert_eq!(response.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["switch_address"], PAIRED_SWITCH);
}

#[test]
fn reconnect_that_cannot_create_the_controller_returns_503_and_keeps_trying_the_new_target() {
    let api = TestApi::new();
    let client = api.start();
    client.post("/api/disconnect");
    api.switches.set_adapter_available(false);
    let response = client.post_json("/api/reconnect", &json!({"switch_address": OTHER_SWITCH}));
    assert_eq!(response.status, StatusCode::SERVICE_UNAVAILABLE);
    let body = client.status();
    assert_eq!(body["switch_address"], OTHER_SWITCH);
    assert_eq!(body["mode"], "reconnect");
    api.switches.set_adapter_available(true);
    api.switches.advance(RETRY_INTERVAL);
    wait_until(|| api.switches.created() == created(&[None]));
}

#[test]
fn listener_for_a_switch_without_link_key_is_kept_while_waiting() {
    let api = TestApi::new();
    let _client = api.start_with(with_target(PAIRED_SWITCH));
    wait_until(|| api.switches.created() == created(&[None]));
    // 待ち受けに移ってからの時間を API が数え始めてから、時計を進める
    wait_for_one_check(&api.systemd);
    api.switches.advance(RETRY_INTERVAL);
    wait_for_one_check(&api.systemd);
    assert_eq!(api.switches.created(), created(&[None]));
}

#[test]
fn listener_for_a_switch_without_link_key_that_stops_is_created_again() {
    let api = TestApi::new();
    let client = api.start_with(with_target(PAIRED_SWITCH));
    wait_until(|| api.switches.created() == created(&[None]));
    api.switches.crash(HANDSHAKE_TIMED_OUT);
    api.switches.advance(RETRY_INTERVAL);
    wait_until(|| api.switches.created() == created(&[None, None]));
    let body = client.status();
    assert_eq!(body["state"], "connecting");
    assert_eq!(body["mode"], "reconnect");
}

/// link key のある Switch へ API がこちらから再接続を試すところを、テストから進める。
struct Reconnecting<'a> {
    switches: &'a Switches,
    systemd: &'a FakeSystemd,
    /// 確かめた試行の回数。次の試行の時刻の前に作られた controller の数をこれと比べ、待ち受けに移った直後のような予定外の
    /// 試行も失敗にする
    attempts: usize,
}

impl<'a> Reconnecting<'a> {
    fn new(api: &'a TestApi) -> Self {
        Self {
            switches: &api.switches,
            systemd: &api.systemd,
            attempts: 0,
        }
    }

    /// `number` 回目の試行を API が始め、controller を作り終えるまで待つ。
    fn wait_for_attempt(&mut self, number: usize) {
        wait_until(|| self.switches.created().len() >= number);
        // 作り終えて次の試行の時刻を決めるまで待ってから時計を進める
        wait_for_one_check(self.systemd);
        assert_eq!(self.switches.created(), vec![Some(BONDED_SWITCH.to_owned()); number]);
        self.attempts = number;
    }

    /// 今の controller が Switch からの接続の待ち受けに移り (こちらからの試行が失敗した等)、API がそれを見るまで待つ。
    fn listen(&self) {
        self.switches.listen();
        wait_for_one_check(self.systemd);
    }

    /// 今の試行が、Switch が接続を受けた後に切られて失敗し、待ち受けに移ったのを API が見るまで待つ。
    fn listen_after_switch_accepts(&self) {
        self.switches.listen_after_switch_accepts();
        wait_for_one_check(self.systemd);
    }

    /// 時計を進めると、`seconds` 秒が過ぎたときに初めて次の試行を始めることを確かめる。
    fn assert_next_attempt_after(&mut self, seconds: u64) {
        self.switches.advance(seconds - 1);
        wait_for_one_check(self.systemd);
        assert_eq!(self.switches.created().len(), self.attempts);
        self.switches.advance(1);
        self.wait_for_attempt(self.attempts + 1);
    }

    /// 時計を `time` 秒まで進め、API がアダプタをリセットするまで待つ。
    fn wait_for_adapter_reset_at(&mut self, time: u64) {
        let resets = self.switches.adapter_resets();
        self.switches.advance(time - self.switches.seconds());
        wait_until(|| self.switches.adapter_resets() == resets + 1);
        // リセットを終えて次の試行の時刻を決めるまで待ってから時計を進める
        wait_for_one_check(self.systemd);
        // 時計を進める間に始まった試行を含める
        self.attempts = self.switches.created().len();
    }

    /// 時計が `time` 秒になる前にはアダプタをリセットせず、なるとリセットすることを確かめる。
    fn assert_adapter_reset_at(&mut self, time: u64) {
        let resets = self.switches.adapter_resets();
        // 次の試行の時刻を過ぎていれば試行が始まり、API が接続する前に待つ 2 秒だけ時計が進む
        self.switches.advance(time - 3 - self.switches.seconds());
        wait_for_one_check(self.systemd);
        assert_eq!(self.switches.adapter_resets(), resets);
        self.wait_for_adapter_reset_at(time);
    }
}

#[test]
fn bonded_switch_that_does_not_answer_is_reconnected_to_at_intervals_doubling_up_to_retry_interval() {
    let api = TestApi::new();
    api.switches.set_device(BONDED_SWITCH, BONDED);
    let _client = api.start_with(Options {
        switch_address: Some(BONDED_SWITCH),
        retry_interval: 45,
        ..Options::default()
    });
    let mut reconnecting = Reconnecting::new(&api);
    reconnecting.wait_for_attempt(1);
    for seconds in [10, 20, 40, 45, 45] {
        reconnecting.listen();
        reconnecting.assert_next_attempt_after(seconds);
    }
}

#[test]
fn reconnect_that_the_switch_accepted_before_failing_is_tried_again_after_10_seconds() {
    let api = TestApi::new();
    api.switches.set_device(BONDED_SWITCH, BONDED);
    let _client = api.start_with(with_target(BONDED_SWITCH));
    let mut reconnecting = Reconnecting::new(&api);
    reconnecting.wait_for_attempt(1);
    reconnecting.listen();
    reconnecting.assert_next_attempt_after(10);
    // 延びた間隔 (20 秒) を待たない
    reconnecting.listen_after_switch_accepts();
    reconnecting.assert_next_attempt_after(10);
    // Switch が応答しない失敗では、また 10 秒から延ばす
    for seconds in [10, 20] {
        reconnecting.listen();
        reconnecting.assert_next_attempt_after(seconds);
    }
}

#[test]
fn reconnect_interval_starts_again_from_10_seconds_once_the_switch_connects() {
    let api = TestApi::new();
    api.switches.set_device(BONDED_SWITCH, BONDED);
    let _client = api.start_with(with_target(BONDED_SWITCH));
    let mut reconnecting = Reconnecting::new(&api);
    reconnecting.wait_for_attempt(1);
    reconnecting.listen();
    reconnecting.assert_next_attempt_after(10);
    api.switches.connect(BONDED_SWITCH);
    wait_for_one_check(&api.systemd);
    // 接続した後に切れると、次の試行の時刻 (作ってから 20 秒後) を待たずに、作ってから 10 秒で作り直す
    api.switches.lose_connection();
    wait_for_one_check(&api.systemd);
    reconnecting.assert_next_attempt_after(10);
    for seconds in [10, 20] {
        reconnecting.listen();
        reconnecting.assert_next_attempt_after(seconds);
    }
}

#[test]
fn reconnect_interval_starts_again_from_10_seconds_after_api_reconnect() {
    let api = TestApi::new();
    api.switches.set_device(BONDED_SWITCH, BONDED);
    let client = api.start_with(with_target(BONDED_SWITCH));
    let mut reconnecting = Reconnecting::new(&api);
    reconnecting.wait_for_attempt(1);
    reconnecting.listen();
    reconnecting.assert_next_attempt_after(10);
    assert_eq!(client.post("/api/reconnect").status, StatusCode::ACCEPTED);
    reconnecting.wait_for_attempt(3);
    for seconds in [10, 20] {
        reconnecting.listen();
        reconnecting.assert_next_attempt_after(seconds);
    }
}

#[test]
fn listener_opened_after_a_long_reconnect_fails_is_kept_for_10_seconds() {
    let api = TestApi::new();
    api.switches.set_device(BONDED_SWITCH, BONDED);
    let _client = api.start_with(with_target(BONDED_SWITCH));
    let mut reconnecting = Reconnecting::new(&api);
    reconnecting.wait_for_attempt(1);
    // 次の試行の時刻 (作ってから 10 秒後) を過ぎてから、試行が失敗して待ち受けに移る
    api.switches.advance(30);
    wait_for_one_check(&api.systemd);
    assert_eq!(api.switches.created().len(), 1);
    reconnecting.listen();
    reconnecting.assert_next_attempt_after(10);
}

#[test]
fn adapter_is_reset_after_10_then_20_minutes_while_the_switch_sleeps_after_dropping_once() {
    let api = TestApi::new();
    api.switches.set_device(BONDED_SWITCH, BONDED);
    let _client = api.start_with(with_target(BONDED_SWITCH));
    let mut reconnecting = Reconnecting::new(&api);
    reconnecting.wait_for_attempt(1);
    reconnecting.listen_after_switch_accepts();
    for _ in 0..2 {
        reconnecting.assert_next_attempt_after(10);
        reconnecting.listen();
    }
    reconnecting.assert_adapter_reset_at(10 * 60);
    reconnecting.assert_next_attempt_after(10);
    reconnecting.listen();
    reconnecting.assert_adapter_reset_at((10 + 20) * 60);
}

#[test]
fn adapter_is_reset_after_2_minutes_of_drops_by_a_switch_that_slept_after_dropping_once() {
    let api = TestApi::new();
    api.switches.set_device(BONDED_SWITCH, BONDED);
    let _client = api.start_with(with_target(BONDED_SWITCH));
    let mut reconnecting = Reconnecting::new(&api);
    reconnecting.wait_for_attempt(1);
    reconnecting.listen_after_switch_accepts();
    for _ in 0..2 {
        reconnecting.assert_next_attempt_after(10);
        reconnecting.listen();
    }
    // スリープの間のリセットで、次のリセットまでの時間が延びる
    reconnecting.wait_for_adapter_reset_at(10 * 60);
    reconnecting.assert_next_attempt_after(10);
    reconnecting.listen_after_switch_accepts();
    reconnecting.assert_adapter_reset_at(api.switches.seconds() + 2 * 60);
}

#[test]
fn api_reconnect_does_not_shorten_the_time_to_the_next_adapter_reset_while_the_switch_keeps_dropping() {
    let api = TestApi::new();
    api.switches.set_device(BONDED_SWITCH, BONDED);
    let client = api.start_with(with_target(BONDED_SWITCH));
    let mut reconnecting = Reconnecting::new(&api);
    reconnecting.wait_for_attempt(1);
    reconnecting.listen_after_switch_accepts();
    let mut counted_from = api.switches.seconds();
    for minutes in [2, 4, 8] {
        reconnecting.assert_adapter_reset_at(counted_from + minutes * 60);
        counted_from += minutes * 60;
        reconnecting.assert_next_attempt_after(10);
        reconnecting.listen_after_switch_accepts();
    }
    assert_eq!(client.post("/api/reconnect").status, StatusCode::ACCEPTED);
    reconnecting.wait_for_attempt(reconnecting.attempts + 1);
    reconnecting.listen_after_switch_accepts();
    // 切られ続けたときの時間は 16 分に延びているので、つながらないときの 10 分が先に来る
    reconnecting.assert_adapter_reset_at(counted_from + 10 * 60);
}

#[test]
fn time_to_the_next_adapter_reset_doubles_up_to_3_hours() {
    let api = TestApi::new();
    api.switches.set_device(BONDED_SWITCH, BONDED);
    let _client = api.start_with(with_target(BONDED_SWITCH));
    let mut reconnecting = Reconnecting::new(&api);
    reconnecting.wait_for_attempt(1);
    let mut reset_at = 0;
    for minutes in [10, 20, 40, 80, 160] {
        reset_at += minutes * 60;
        reconnecting.wait_for_adapter_reset_at(reset_at);
    }
    reconnecting.assert_adapter_reset_at(reset_at + 3 * 60 * 60);
}

#[test]
fn time_to_the_next_adapter_reset_starts_again_from_10_minutes_once_the_switch_connects() {
    let api = TestApi::new();
    api.switches.set_device(BONDED_SWITCH, BONDED);
    let _client = api.start_with(with_target(BONDED_SWITCH));
    let mut reconnecting = Reconnecting::new(&api);
    reconnecting.wait_for_attempt(1);
    reconnecting.wait_for_adapter_reset_at(10 * 60);
    reconnecting.assert_next_attempt_after(10);
    api.switches.connect(BONDED_SWITCH);
    wait_for_one_check(&api.systemd);
    api.switches.lose_connection();
    wait_for_one_check(&api.systemd);
    reconnecting.assert_adapter_reset_at(api.switches.seconds() + 10 * 60);
}

#[test]
fn time_to_the_next_adapter_reset_starts_again_from_10_minutes_after_api_reconnect() {
    let api = TestApi::new();
    api.switches.set_device(BONDED_SWITCH, BONDED);
    let client = api.start_with(with_target(BONDED_SWITCH));
    let mut reconnecting = Reconnecting::new(&api);
    reconnecting.wait_for_attempt(1);
    reconnecting.wait_for_adapter_reset_at(10 * 60);
    assert_eq!(client.post("/api/reconnect").status, StatusCode::ACCEPTED);
    reconnecting.wait_for_attempt(2);
    reconnecting.assert_adapter_reset_at(api.switches.seconds() + 10 * 60);
}

#[test]
fn time_to_the_next_adapter_reset_starts_again_from_2_minutes_after_api_disconnect() {
    let api = TestApi::new();
    api.switches.set_device(BONDED_SWITCH, BONDED);
    let client = api.start_with(with_target(BONDED_SWITCH));
    let mut reconnecting = Reconnecting::new(&api);
    reconnecting.wait_for_attempt(1);
    reconnecting.listen_after_switch_accepts();
    reconnecting.wait_for_adapter_reset_at(api.switches.seconds() + 2 * 60);
    assert_eq!(client.post("/api/disconnect").status, StatusCode::OK);
    assert_eq!(client.post("/api/reconnect").status, StatusCode::ACCEPTED);
    reconnecting.wait_for_attempt(2);
    reconnecting.listen_after_switch_accepts();
    reconnecting.assert_adapter_reset_at(api.switches.seconds() + 2 * 60);
}

#[test]
fn time_to_the_next_adapter_reset_does_not_include_the_time_spent_on_the_previous_target() {
    let api = TestApi::new();
    api.switches.set_device(BONDED_SWITCH, BONDED);
    let client = api.start_with(with_target(BONDED_SWITCH));
    let mut reconnecting = Reconnecting::new(&api);
    reconnecting.wait_for_attempt(1);
    api.switches.advance(9 * 60);
    reconnecting.wait_for_attempt(2);
    let response = client.post_json("/api/reconnect", &json!({"switch_address": PAIRED_SWITCH}));
    assert_eq!(response.status, StatusCode::ACCEPTED);
    wait_for_one_check(&api.systemd);
    reconnecting.assert_adapter_reset_at(api.switches.seconds() + 10 * 60);
}

#[test]
fn time_to_the_next_adapter_reset_starts_again_from_10_minutes_once_a_sleeping_switch_accepts_a_connection() {
    let api = TestApi::new();
    api.switches.set_device(BONDED_SWITCH, BONDED);
    let _client = api.start_with(with_target(BONDED_SWITCH));
    let mut reconnecting = Reconnecting::new(&api);
    reconnecting.wait_for_attempt(1);
    reconnecting.listen_after_switch_accepts();
    // 切られ続けたときの時間を 16 分に延ばし、起きた後につながらないときの 10 分が先に来るようにする
    let mut reset_at = api.switches.seconds();
    for minutes in [2, 4, 8] {
        reset_at += minutes * 60;
        reconnecting.wait_for_adapter_reset_at(reset_at);
    }
    // スリープの間のリセットで、つながらないときの時間を 20 分に延ばす
    for _ in 0..2 {
        reconnecting.assert_next_attempt_after(10);
        reconnecting.listen();
    }
    reconnecting.wait_for_adapter_reset_at(reset_at + 10 * 60);
    reconnecting.assert_next_attempt_after(10);
    reconnecting.listen_after_switch_accepts();
    reconnecting.assert_adapter_reset_at(api.switches.seconds() + 10 * 60);
}

#[test]
fn adapter_is_not_reset_while_disconnected_or_pairing() {
    for path in ["/api/disconnect", "/api/pair"] {
        let api = TestApi::new();
        api.switches.set_device(BONDED_SWITCH, BONDED);
        let client = api.start_with(with_target(BONDED_SWITCH));
        Reconnecting::new(&api).wait_for_attempt(1);
        assert!(client.post(path).status.is_success(), "{path}");
        wait_for_one_check(&api.systemd);
        api.switches.advance(10 * 60);
        wait_for_one_check(&api.systemd);
        assert_eq!(api.switches.adapter_resets(), 0, "{path}");
    }
}

#[test]
fn adapter_reset_waits_until_the_listener_has_been_open_for_10_seconds() {
    let api = TestApi::new();
    api.switches.set_device(BONDED_SWITCH, BONDED);
    let _client = api.start_with(with_target(BONDED_SWITCH));
    let mut reconnecting = Reconnecting::new(&api);
    reconnecting.wait_for_attempt(1);
    api.switches.advance(10 * 60 - 5);
    reconnecting.wait_for_attempt(2);
    reconnecting.listen();
    reconnecting.assert_adapter_reset_at(api.switches.seconds() + 10);
}

#[test]
fn switch_connecting_to_the_listener_is_not_interrupted_by_an_adapter_reset() {
    let api = TestApi::new();
    api.switches.set_device(BONDED_SWITCH, BONDED);
    let client = api.start_with(with_target(BONDED_SWITCH));
    let mut reconnecting = Reconnecting::new(&api);
    reconnecting.wait_for_attempt(1);
    api.switches.advance(10 * 60 - 5);
    reconnecting.wait_for_attempt(2);
    reconnecting.listen();
    api.switches.start_handshake();
    wait_for_one_check(&api.systemd);
    api.switches.advance(30);
    wait_for_one_check(&api.systemd);
    assert_eq!(api.switches.adapter_resets(), 0);
    api.switches.connect(BONDED_SWITCH);
    assert_eq!(client.status()["state"], "connected");
}

#[test]
fn adapter_that_cannot_be_reset_keeps_waiting_for_the_switch_and_reports_why() {
    let api = TestApi::new();
    api.switches.set_adapter_resettable(false);
    let client = api.start_with(with_target(PAIRED_SWITCH));
    wait_until(|| api.switches.created() == created(&[None]));
    wait_for_one_check(&api.systemd);
    api.switches.advance(10 * 60);
    wait_until(|| client.status()["error"] == ADAPTER_NOT_RESETTABLE);
    assert_eq!(api.switches.adapter_resets(), 0);
    api.switches.connect(PAIRED_SWITCH);
    assert_eq!(client.status()["state"], "connected");
    assert_eq!(api.switches.created(), created(&[None]));
}

#[test]
fn adapter_that_does_not_come_back_after_a_reset_is_reset_again_while_pairing() {
    let api = TestApi::new();
    api.switches.set_device(BONDED_SWITCH, BONDED);
    let client = api.start_with(with_target(BONDED_SWITCH));
    let mut reconnecting = Reconnecting::new(&api);
    reconnecting.wait_for_attempt(1);
    api.switches.lose_adapter_on_next_reset();
    reconnecting.wait_for_adapter_reset_at(10 * 60);
    assert_eq!(client.post("/api/pair").status, StatusCode::SERVICE_UNAVAILABLE);
    reconnecting.wait_for_adapter_reset_at(api.switches.seconds() + RETRY_INTERVAL);
    api.switches.advance(10);
    wait_until(|| api.switches.created() == created(&[Some(BONDED_SWITCH), None]));
    let body = client.status();
    assert_eq!(body["state"], "connecting");
    assert_eq!(body["mode"], "pairing");
}

#[test]
fn reconnecting_to_a_bonded_switch_that_does_not_finish_is_started_again() {
    let api = TestApi::new();
    api.switches.set_device(BONDED_SWITCH, BONDED);
    let _client = api.start_with(with_target(BONDED_SWITCH));
    wait_until(|| api.switches.created() == created(&[Some(BONDED_SWITCH)]));
    // Controller が再接続を見始める時刻 (1 秒の周期のどこか) に合わせられないので、作り直すまで時間を進め続ける
    wait_until(|| {
        api.switches.advance(RETRY_INTERVAL);
        api.switches.created() == created(&[Some(BONDED_SWITCH), Some(BONDED_SWITCH)])
    });
}

#[test]
fn disconnect_stops_connecting_but_keeps_the_target() {
    let api = TestApi::new();
    let client = api.start_connected();
    let response = client.post("/api/disconnect");
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.json()["state"], "disconnected");
    assert_eq!(response.json()["mode"], "stopped");
    assert_eq!(response.json()["switch_address"], PAIRED_SWITCH);
    api.switches.advance(RETRY_INTERVAL);
    wait_for_one_check(&api.systemd);
    assert_eq!(client.status()["state"], "disconnected");
    assert_eq!(api.switches.created(), created(&[None]));
}

#[test]
fn reconnect_after_disconnect_uses_the_kept_target() {
    let api = TestApi::new();
    let client = api.start_connected();
    client.post("/api/disconnect");
    let response = client.post("/api/reconnect");
    assert_eq!(response.status, StatusCode::ACCEPTED);
    assert_eq!(response.json()["mode"], "reconnect");
    assert_eq!(response.json()["switch_address"], PAIRED_SWITCH);
    assert_eq!(api.switches.created(), created(&[None, None]));
}

#[test]
fn a_different_switch_connecting_while_waiting_gets_no_input() {
    let api = TestApi::new();
    let client = api.start_with(with_target(PAIRED_SWITCH));
    wait_until(|| api.switches.created() == created(&[None]));
    api.switches.connect(OTHER_SWITCH);
    let body = client.status();
    assert_eq!(body["state"], "connecting");
    assert_eq!(body["switch_address"], PAIRED_SWITCH);
    assert_eq!(
        client.post_json("/api/press", &json!({"buttons": ["a"]})).status,
        StatusCode::CONFLICT
    );
    assert!(api.switches.sent().is_empty());
}

#[test]
fn target_is_remembered_after_the_api_restarts() {
    let api = TestApi::new();
    {
        let client = api.start();
        client.post("/api/pair");
        api.switches.connect(OTHER_SWITCH);
        wait_until(|| client.status()["switch_address"] == OTHER_SWITCH);
    }
    let client = api.start();
    let body = client.status();
    // 本体からの再接続を待ち受け直す
    wait_until(|| api.switches.created() == created(&[None, None]));
    assert_eq!(body["switch_address"], OTHER_SWITCH);
    assert_eq!(body["mode"], "reconnect");
}

#[test]
fn pairing_stops_with_the_previous_target_when_the_api_restarts() {
    let api = TestApi::new();
    {
        let client = api.start_with(with_target(PAIRED_SWITCH));
        wait_until(|| api.switches.created() == created(&[None]));
        client.post("/api/pair");
    }
    // 前の対象は SWITCH_ADDRESS ではなく、残した file から読む
    let client = api.start();
    api.switches.advance(RETRY_INTERVAL);
    wait_for_one_check(&api.systemd);
    let body = client.status();
    assert_eq!(body["mode"], "stopped");
    assert_eq!(body["switch_address"], PAIRED_SWITCH);
    assert_eq!(api.switches.created(), created(&[None, None]));
}

#[test]
fn target_is_forgotten_when_the_saved_file_is_removed() {
    let api = TestApi::new();
    {
        let client = api.start();
        client.post("/api/pair");
        api.switches.connect(OTHER_SWITCH);
        wait_until(|| client.status()["switch_address"] == OTHER_SWITCH);
        client.post("/api/disconnect");
    }
    std::fs::remove_file(api.state_directory().join("reconnect-target.json")).expect("the file exists");
    let client = api.start();
    let body = client.status();
    assert_eq!(body["switch_address"], json!(null));
    assert_eq!(body["mode"], "reconnect");
}

#[test]
fn switch_that_connects_right_before_the_api_stops_is_remembered() {
    let api = TestApi::new();
    {
        let client = api.start();
        client.post("/api/pair");
        api.switches.connect(OTHER_SWITCH);
    }
    let client = api.start();
    let body = client.status();
    assert_eq!(body["switch_address"], OTHER_SWITCH);
    assert_eq!(body["mode"], "reconnect");
}

#[test]
fn disconnect_is_remembered_after_the_api_restarts() {
    let api = TestApi::new();
    {
        let client = api.start();
        client.post("/api/pair");
        api.switches.connect(OTHER_SWITCH);
        wait_until(|| client.status()["switch_address"] == OTHER_SWITCH);
        client.post("/api/disconnect");
    }
    let client = api.start();
    api.switches.advance(RETRY_INTERVAL);
    wait_for_one_check(&api.systemd);
    let body = client.status();
    assert_eq!(body["mode"], "stopped");
    assert_eq!(body["switch_address"], OTHER_SWITCH);
    assert_eq!(api.switches.created(), created(&[None]));
}

#[test]
fn disconnect_that_could_not_be_saved_is_saved_once_the_directory_is_back() {
    let api = TestApi::new();
    let state_directory = api.state_directory();
    {
        let client = api.start();
        client.post("/api/pair");
        api.switches.connect(OTHER_SWITCH);
        wait_until(|| client.status()["switch_address"] == OTHER_SWITCH);
        let saved = state_directory.join("reconnect-target.json");
        let before = std::fs::read(&saved).expect("the target is saved");
        let moved = state_directory.with_file_name("moved");
        std::fs::rename(&state_directory, &moved).expect("the directory moves");
        client.post("/api/disconnect");
        std::fs::rename(&moved, &state_directory).expect("the directory moves back");
        wait_until(|| std::fs::read(&saved).expect("the file exists") != before);
    }
    let client = api.start();
    assert_eq!(client.status()["mode"], "stopped");
}

#[test]
fn disconnect_right_after_a_switch_connects_keeps_that_switch_as_the_target() {
    let api = TestApi::new();
    let client = api.start();
    client.post("/api/pair");
    api.switches.connect(OTHER_SWITCH);
    let response = client.post("/api/disconnect");
    assert_eq!(response.json()["switch_address"], OTHER_SWITCH);
}

#[test]
fn target_from_the_setting_is_remembered_after_the_setting_is_removed() {
    let api = TestApi::new();
    drop(api.start_with(with_target(PAIRED_SWITCH)));
    let client = api.start();
    assert_eq!(client.status()["switch_address"], PAIRED_SWITCH);
}

#[test]
fn remembered_target_takes_precedence_over_the_switch_address_setting() {
    let api = TestApi::new();
    {
        let client = api.start();
        client.post("/api/pair");
        api.switches.connect(OTHER_SWITCH);
        wait_until(|| client.status()["switch_address"] == OTHER_SWITCH);
    }
    let client = api.start_with(with_target(PAIRED_SWITCH));
    assert_eq!(client.status()["switch_address"], OTHER_SWITCH);
}

#[test]
fn api_does_not_start_when_the_remembered_target_is_unreadable() {
    let api = TestApi::new();
    {
        let client = api.start();
        client.post("/api/pair");
        api.switches.connect(OTHER_SWITCH);
        wait_until(|| client.status()["switch_address"] == OTHER_SWITCH);
    }
    let saved = api.state_directory().join("reconnect-target.json");
    std::fs::write(&saved, "{").expect("the file is writable");
    let error = api.try_start(Options::default()).err().expect("the API does not start");
    assert!(error.to_string().contains("reconnect-target.json"), "{error}");
}

#[test]
fn status_reports_what_bluez_knows_about_the_target() {
    let api = TestApi::new();
    api.switches.set_device(BONDED_SWITCH, BONDED);
    let client = api.start_with(with_target(BONDED_SWITCH));
    wait_until(|| api.switches.created() == created(&[Some(BONDED_SWITCH)]));
    // API は controller を作る前に残った接続を切るので、接続は作った後に起こす
    api.switches.set_device_connected(BONDED_SWITCH, true);
    assert_eq!(
        client.status()["bluetooth"],
        json!({
            "adapter_address": ADAPTER_ADDRESS,
            "switch_paired": true,
            "switch_bonded": true,
            "switch_connected": true,
        })
    );
}

#[test]
fn error_stays_until_a_switch_connects() {
    let api = TestApi::new();
    let client = api.start();
    client.post("/api/pair");
    api.switches.crash(HANDSHAKE_TIMED_OUT);
    api.switches.advance(RETRY_INTERVAL);
    wait_until(|| api.switches.created().len() == 2);
    assert_eq!(client.status()["error"], HANDSHAKE_TIMED_OUT);
    api.switches.connect(OTHER_SWITCH);
    wait_until(|| client.status()["error"].is_null());
}

#[test]
fn player_is_null_once_the_switch_is_not_connected() {
    let api = TestApi::new();
    let client = api.start_connected();
    api.switches.crash(HANDSHAKE_TIMED_OUT);
    assert_eq!(client.status()["player"], json!(null));
}

#[test]
fn adapter_address_is_null_without_a_controller() {
    let api = TestApi::new();
    let client = api.start_connected();
    let body = client.post("/api/disconnect").json();
    assert_eq!(body["bluetooth"]["adapter_address"], json!(null));
}

#[test]
fn switch_address_is_in_upper_case() {
    let api = TestApi::new();
    let client = api.start();
    let response = client.post_json(
        "/api/reconnect",
        &json!({"switch_address": PAIRED_SWITCH.to_lowercase()}),
    );
    assert_eq!(response.json()["switch_address"], PAIRED_SWITCH);
}

#[test]
fn status_without_bluetoothd_has_no_bluetooth_state() {
    let api = TestApi::new();
    api.switches.set_bluetoothd_available(false);
    let client = api.start();
    assert_eq!(client.status()["bluetooth"], json!(null));
}

#[test]
fn controller_that_stops_while_connected_is_crashed_and_created_again() {
    let api = TestApi::new();
    let client = api.start_connected();
    api.switches
        .crash("the controller session panicked: report out of range");
    let body = client.status();
    assert_eq!(body["state"], "crashed");
    assert_eq!(body["error"], "the controller session panicked: report out of range");
    api.switches.advance(RETRY_INTERVAL);
    wait_until(|| api.switches.created() == created(&[None, None]));
}
