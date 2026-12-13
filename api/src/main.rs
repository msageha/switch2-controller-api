//! API のサーバー。systemd の unit が起動する。

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use switch2_controller_api::app;
use switch2_controller_api::bluetooth::SystemClock;
use switch2_controller_api::controller::Controller;
use switch2_controller_api::settings::Settings;
use switch2_controller_api::system::SystemBluetooth;
use switch2_controller_api::systemd::Notifier;
use tokio::net::TcpListener;
use tokio::signal::unix::{SignalKind, signal};
use tracing::error;

/// API が待ち受ける address
const LISTEN_ADDRESS: &str = "0.0.0.0:8000";

fn main() -> ExitCode {
    // journal が時刻を付けるので、時刻は出さない
    tracing_subscriber::fmt().without_time().with_ansi(false).init();
    let result = match std::env::args().nth(1).as_deref() {
        None => run(),
        // deploy が、動いている API を止める前に、新しい版が今の設定を受け付けるかを確かめる
        Some("check") => load().map(|_| ()),
        Some(other) => Err(format!(
            "unknown argument {other:?}: run without arguments to serve the API, or with 'check' to check the settings"
        )),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            error!("{message}");
            ExitCode::FAILURE
        }
    }
}

/// 環境変数の設定と、web UI のビルド結果を置いた directory。
fn load() -> Result<(Settings, PathBuf), String> {
    let settings = Settings::from_env().map_err(|error| error.to_string())?;
    // web UI のビルド結果は、実行ファイルと同じ directory の static/ に置く (deploy/install.sh)
    let static_directory = std::env::current_exe()
        .map_err(|error| format!("cannot locate the executable: {error}"))?
        .with_file_name("static");
    if !static_directory.join("index.html").is_file() {
        return Err(format!(
            "the web UI is missing: {} has no index.html",
            static_directory.display()
        ));
    }
    Ok((settings, static_directory))
}

fn run() -> Result<(), String> {
    let (settings, static_directory) = load()?;
    let notifier = Notifier::from_env().map_err(|error| format!("cannot read NOTIFY_SOCKET: {error}"))?;
    let controller = Controller::new(
        Arc::new(SystemBluetooth::default()),
        Arc::new(SystemClock),
        notifier.clone(),
        settings.switch_address,
        settings.retry_interval,
        settings.state_directory.as_deref(),
    )
    .map_err(|error| error.to_string())?;
    controller.start();
    let runtime = tokio::runtime::Runtime::new().map_err(|error| format!("cannot start the runtime: {error}"))?;
    let served = runtime.block_on(async {
        let listener = TcpListener::bind(LISTEN_ADDRESS)
            .await
            .map_err(|error| format!("cannot listen on {LISTEN_ADDRESS}: {error}"))?;
        let app = app::router(Arc::clone(&controller), Arc::new(settings), &static_directory);
        app::serve(listener, app, &notifier, shutdown_requested())
            .await
            .map_err(|error| format!("the server failed: {error}"))
    });
    controller.close();
    served
}

/// systemd が止めるときの SIGTERM か、端末の Ctrl-C (SIGINT) を受けるまで待つ。
async fn shutdown_requested() {
    let mut terminate = signal(SignalKind::terminate()).expect("cannot handle SIGTERM");
    let mut interrupt = signal(SignalKind::interrupt()).expect("cannot handle SIGINT");
    tokio::select! {
        _ = terminate.recv() => {}
        _ = interrupt.recv() => {}
    }
}
