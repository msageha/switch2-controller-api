//! systemd の service として動かす API (README「デプロイ」): 起動の通知と要求への応答、watchdog への通知、起動できないとき。

mod support;

use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::sync::Arc;

use support::{Options, PAIRED_SWITCH, RETRY_INTERVAL, TempDir, TestApi, wait_until};
use switch2_controller_api::app;
use switch2_controller_api::controller::Controller;
use switch2_controller_api::settings::Settings;

/// `port` の API に GET を送り、応答の status code を返す。
fn get(port: u16, path: &str) -> u16 {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("the API listens");
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
    )
    .expect("the request is sent");
    let mut response = String::new();
    stream.read_to_string(&mut response).expect("the response is read");
    response
        .split(' ')
        .nth(1)
        .expect("a status line")
        .parse()
        .expect("a status code")
}

#[test]
fn api_served_over_tcp_tells_systemd_it_is_ready_and_answers_requests() {
    let api = TestApi::new();
    let state = TempDir::new();
    let settings = Arc::new(Settings {
        state_directory: Some(state.path().to_path_buf()),
        ..Settings::default()
    });
    let controller = Controller::new(
        Arc::new(api.switches.clone()),
        Arc::new(api.switches.clone()),
        api.systemd.notifier(),
        None,
        settings.retry_interval,
        settings.state_directory.as_deref(),
    )
    .expect("the controller starts");
    controller.start();
    let runtime = tokio::runtime::Runtime::new().expect("a runtime");
    let listener = runtime
        .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
        .expect("a port is free");
    let port = listener.local_addr().expect("an address").port();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let router = app::router(Arc::clone(&controller), settings, Path::new("/nonexistent"));
    let notifier = api.systemd.notifier();
    let server = runtime.spawn(async move {
        app::serve(listener, router, &notifier, async {
            let _ = stopped.await;
        })
        .await
    });
    wait_until(|| api.systemd.take_notifications().contains(&"READY=1".to_owned()));
    assert_eq!(get(port, "/api/health"), 200);
    assert_eq!(get(port, "/api/status"), 200);
    stop.send(()).expect("the server runs");
    runtime
        .block_on(server)
        .expect("the server task ends")
        .expect("the server stops cleanly");
    controller.close();
}

#[test]
fn api_that_cannot_register_its_pairing_agent_does_not_start() {
    let api = TestApi::new();
    api.switches.set_agent_fails(true);
    let error = api.try_start(Options::default()).err().expect("the API does not start");
    assert!(error.to_string().contains("agent"), "{error}");
    assert!(!api.systemd.take_notifications().contains(&"READY=1".to_owned()));
}

#[test]
fn api_keeps_telling_the_systemd_watchdog_that_it_is_alive() {
    let api = TestApi::new();
    let _client = api.start();
    let mut watchdogs = 0;
    wait_until(|| {
        watchdogs += api
            .systemd
            .take_notifications()
            .iter()
            .filter(|n| *n == "WATCHDOG=1")
            .count();
        watchdogs >= 2
    });
}

#[test]
fn reconnecting_continues_while_systemd_does_not_take_notifications() {
    let mut api = TestApi::new();
    let client = api.start_with(Options {
        switch_address: Some(PAIRED_SWITCH),
        ..Options::default()
    });
    wait_until(|| api.switches.created() == vec![None]);
    // 通知の socket が無くなり、Controller は周期ごとの watchdog への通知を送れない
    api.systemd.close();
    // 2 回目は、1 回目に作り直した周期が通知に失敗した後の周期で作り直す
    for _ in 0..2 {
        let created = api.switches.created().len();
        api.switches.crash("cannot create a Bluetooth socket");
        api.switches.advance(RETRY_INTERVAL);
        wait_until(|| api.switches.created().len() == created + 1);
    }
    drop(client);
}
