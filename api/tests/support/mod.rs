//! テストが使う偽物と補助関数。
//!
//! API は本物の app (middleware・endpoint)・Controller を通して、HTTP の要求で呼ぶ。Bluetooth の向こう側はテストから制御
//! できないので、境界 ([`Bluetooth`]・[`Clock`]) で偽物にする。
//!
//! - bluetoothd: [`Switches`] が決めたアダプタと機器を返す。問い合わせの失敗と、応答しない bluetoothd も起こせる
//! - kernel の MGMT: link key の変化を知らせない (ペアリングした Switch の key も受け取らない)。Switch との接続を切ると、
//!   bluetoothd の状態でもその機器を切断したことにする
//! - controller の session (Switch と HID で話す thread): 作られた session の状態を、テストが [`Switches`] から変える
//!   (Switch の接続・切断・session の失敗・入力の完了)。session に送られた入力を記録する
//! - Controller が経過を測る時計: テストが進めたときと、Controller が sleep したときだけ進む
//! - API が通知を送る systemd: [`FakeSystemd`] が受け取る

#![allow(dead_code, reason = "各テストの crate は、この module の一部だけを使う")]

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::os::unix::net::UnixDatagram;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::{Body, Bytes};
use axum::http::{HeaderMap, Method, Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::Value;
use switch2_controller_api::app;
use switch2_controller_api::bluetooth::{
    Adapter, Address, Bluetooth, BluezObjects, Clock, Device, LinkKey, LinkKeyEvent, LinkKeyEvents, Session,
    SessionCommand, SessionPhase, SessionState, SessionTarget,
};
use switch2_controller_api::controller::{Controller, StartError};
use switch2_controller_api::errors::AdapterUnavailableError;
use switch2_controller_api::input_macro::Macro;
use switch2_controller_api::settings::Settings;
use switch2_controller_api::systemd::Notifier;
use tower::ServiceExt;

pub const ADAPTER_PATH: &str = "/org/bluez/hci0";
pub const ADAPTER_ADDRESS: &str = "01:02:03:04:05:06";
/// Host の検査を通る、API の URL
pub const BASE_URL: &str = "http://127.0.0.1:8000";
/// Switch 2 のように、BlueZ が link key を保存していない Switch
pub const PAIRED_SWITCH: &str = "AA:BB:CC:DD:EE:FF";
pub const OTHER_SWITCH: &str = "11:22:33:44:55:66";
/// BlueZ が link key を保存している (Bonded) Switch
pub const BONDED_SWITCH: &str = "77:88:99:AA:BB:CC";
/// テストの API が使う RETRY_INTERVAL (設定の既定値)
pub const RETRY_INTERVAL: u64 = 60;
/// README「入力」の、API のボタンの名前と、macro に書く同じ入力の名前 (README は同じ順に並べる)
pub const BUTTON_INPUTS: [(&str, &str); 18] = [
    ("a", "A"),
    ("b", "B"),
    ("x", "X"),
    ("y", "Y"),
    ("l", "L"),
    ("r", "R"),
    ("zl", "ZL"),
    ("zr", "ZR"),
    ("plus", "PLUS"),
    ("minus", "MINUS"),
    ("home", "HOME"),
    ("capture", "CAPTURE"),
    ("l3", "L_STICK_PRESS"),
    ("r3", "R_STICK_PRESS"),
    ("up", "DPAD_UP"),
    ("down", "DPAD_DOWN"),
    ("left", "DPAD_LEFT"),
    ("right", "DPAD_RIGHT"),
];
pub const STICK_INPUTS: [(&str, &str); 2] = [("left", "L_STICK"), ("right", "R_STICK")];
/// USB でないアダプタをリセットできない理由
pub const ADAPTER_NOT_RESETTABLE: &str = "cannot reset the Bluetooth adapter hci0: it is not a USB adapter";
/// 応答しない bluetoothd への問い合わせが打ち切られるまでの時間
const BLUETOOTHD_TIMEOUT: Duration = Duration::from_secs(2);

pub fn address(text: &str) -> Address {
    text.parse().expect("a valid address")
}

/// 次に作る session の始まり方。
enum Start {
    /// 作る途中で、理由を残して止まる
    Fails(String),
    /// initializing から、reconnecting を経ずに Switch へ接続する (API が reconnecting を見る前に接続を終えた場合)
    ConnectsWhileInitializing,
}

/// BlueZ が知っている機器の状態。
#[derive(Clone, Copy)]
pub struct DeviceFlags {
    pub paired: bool,
    pub bonded: bool,
    pub connected: bool,
}

pub const BONDED: DeviceFlags = DeviceFlags {
    paired: true,
    bonded: true,
    connected: false,
};

struct FakeSession {
    state: Arc<Mutex<SessionState>>,
    /// 接続を受ける Switch。ペアリングの待ち受けでは、最初に接続した Switch
    target: Option<Address>,
    stopped: bool,
}

#[expect(
    clippy::struct_excessive_bools,
    reason = "テストが別々に切り替える、bluetoothd と BlueZ の状態"
)]
struct World {
    now: Duration,
    devices: BTreeMap<Address, DeviceFlags>,
    /// false なら、bluetoothd への問い合わせはすぐに失敗する (bluetoothd が動いていない)
    bluetoothd_available: bool,
    /// true なら、bluetoothd は応答せず、問い合わせは期限まで待ってから失敗する
    bluetoothd_hangs: bool,
    adapter_available: bool,
    /// false なら、アダプタは USB の機器でなく、リセットできない
    adapter_resettable: bool,
    /// true なら、アダプタの USB のリセットは、リセットできることを確かめた後に失敗する
    adapter_reset_fails: bool,
    /// true なら、次にリセットしたアダプタは現れ直さない
    next_reset_loses_adapter: bool,
    /// アダプタを USB でリセットした回数 (失敗したリセットを含む)
    adapter_resets: usize,
    /// true なら、ペアリングを承認する agent を BlueZ に登録できない
    agent_fails: bool,
    /// bluetoothd に問い合わせた回数
    queries: usize,
    /// 作らせた session ごとの、こちらから再接続する相手 (待ち受けなら None)
    created: Vec<Option<Address>>,
    /// session に送った命令
    sent: Vec<SessionCommand>,
    sessions: Vec<FakeSession>,
    next_start: Option<Start>,
    /// 次に bluetoothd へ問い合わせている間に、今の session へ接続する Switch
    connects_during_query: Option<&'static str>,
    /// 次に session を止めている間に、止める session へ接続する Switch
    connects_while_stopping: Option<&'static str>,
    /// true なら、次の bluetoothd への問い合わせだけが失敗する
    next_query_fails: bool,
    /// true なら、次に session を止め終えた後、bluetoothd が問い合わせに答えなくなる
    bluetoothd_stops_after_stopping: bool,
}

/// テストが決める Bluetooth の向こう側 (Switch と BlueZ) の状態と、session に届いたもの。
#[derive(Clone)]
pub struct Switches(Arc<Mutex<World>>);

impl Default for Switches {
    fn default() -> Self {
        Self(Arc::new(Mutex::new(World {
            // 0 から始め、整数の秒を足した時刻もその差も丸められないようにする
            now: Duration::ZERO,
            devices: BTreeMap::new(),
            bluetoothd_available: true,
            bluetoothd_hangs: false,
            adapter_available: true,
            adapter_resettable: true,
            adapter_reset_fails: false,
            next_reset_loses_adapter: false,
            adapter_resets: 0,
            agent_fails: false,
            queries: 0,
            created: Vec::new(),
            sent: Vec::new(),
            sessions: Vec::new(),
            next_start: None,
            connects_during_query: None,
            connects_while_stopping: None,
            next_query_fails: false,
            bluetoothd_stops_after_stopping: false,
        })))
    }
}

impl Switches {
    fn world(&self) -> MutexGuard<'_, World> {
        self.0.lock().expect("the fake world is not poisoned")
    }

    fn current_session(&self) -> Arc<Mutex<SessionState>> {
        let world = self.world();
        let session = world
            .sessions
            .iter()
            .rev()
            .find(|session| !session.stopped)
            .expect("a controller exists");
        Arc::clone(&session.state)
    }

    fn update_session(&self, change: impl FnOnce(&mut SessionState)) {
        change(&mut self.current_session().lock().expect("not poisoned"));
    }

    /// 今の session に `address` の Switch が接続し、player 1 を割り当てる。session の対象と別の Switch は、実際の session
    /// と同じく handshake の前に切られ、session の状態は変わらない。
    pub fn connect(&self, address: &str) {
        let index = self
            .world()
            .sessions
            .iter()
            .rposition(|session| !session.stopped)
            .expect("a controller exists");
        self.connect_session(index, address);
    }

    /// `index` 番目に作った session に `address` の Switch が接続する ([`Self::connect`])。
    fn connect_session(&self, index: usize, address: &str) {
        let address = self::address(address);
        let state = {
            let mut world = self.world();
            let session = &mut world.sessions[index];
            if *session.target.get_or_insert(address) != address {
                return;
            }
            Arc::clone(&session.state)
        };
        let mut state = state.lock().expect("not poisoned");
        if state.phase == SessionPhase::Reconnecting {
            state.reconnect_accepted = true;
        } else {
            state.first_connection.get_or_insert(address);
        }
        state.phase = SessionPhase::Connected;
        state.player = Some(1);
    }

    /// 今の session と Switch の、player 番号が決まった接続が切れる。session は切断を検知すると終わる。
    pub fn lose_connection(&self) {
        self.update_session(|state| state.phase = SessionPhase::Disconnected);
    }

    /// 今の session が、Switch からの接続の待ち受けに移る (再接続に失敗すると待ち受ける)。
    pub fn listen(&self) {
        self.update_session(|state| {
            state.reconnect_failed = true;
            state.phase = SessionPhase::Connecting;
        });
    }

    /// 今の session の再接続の試行が、Switch が接続を受けた後に切られて失敗し、待ち受けに移る。
    pub fn listen_after_switch_accepts(&self) {
        self.update_session(|state| {
            state.reconnect_accepted = true;
            state.reconnect_failed = true;
            state.phase = SessionPhase::Connecting;
        });
    }

    /// 待ち受けている今の session に Switch が接続し、handshake を始める。[`Self::connect`] で終える。
    pub fn start_handshake(&self) {
        self.update_session(|state| {
            state.handshakes += 1;
            state.phase = SessionPhase::Handshaking;
        });
    }

    /// 今の session が、理由として `error` を残して止まる。
    pub fn crash(&self, error: &str) {
        self.update_session(|state| state.phase = SessionPhase::Crashed(error.to_owned()));
    }

    /// 今の session が `id` の入力を実行し終える。
    pub fn finish(&self, id: &str) {
        let now = self.world().now;
        self.update_session(|state| state.finished_input = Some((id.to_owned(), now)));
    }

    pub fn advance(&self, seconds: u64) {
        self.world().now += Duration::from_secs(seconds);
    }

    /// 時計が指す秒数。
    pub fn seconds(&self) -> u64 {
        self.world().now.as_secs()
    }

    pub fn next_controller_fails(&self, error: &str) {
        self.world().next_start = Some(Start::Fails(error.to_owned()));
    }

    pub fn next_controller_connects_while_initializing(&self) {
        self.world().next_start = Some(Start::ConnectsWhileInitializing);
    }

    /// 次の bluetoothd への問い合わせの応答を待つ間に、`address` の Switch が今の session へ接続する ([`Self::connect`])。
    /// 問い合わせが失敗するときも接続する。
    pub fn connect_during_next_query(&self, address: &'static str) {
        self.world().connects_during_query = Some(address);
    }

    /// 次に session を止め終えるまでに、`address` の Switch が止める session へ接続する ([`Self::connect`])。
    pub fn connect_while_next_stopping(&self, address: &'static str) {
        self.world().connects_while_stopping = Some(address);
    }

    pub fn created(&self) -> Vec<Option<String>> {
        self.world()
            .created
            .iter()
            .map(|address| address.map(|address| address.to_string()))
            .collect()
    }

    pub fn sent(&self) -> Vec<SessionCommand> {
        self.world().sent.clone()
    }

    pub fn queries(&self) -> usize {
        self.world().queries
    }

    pub fn set_device(&self, address: &str, flags: DeviceFlags) {
        self.world().devices.insert(self::address(address), flags);
    }

    pub fn set_device_connected(&self, address: &str, connected: bool) {
        if let Some(device) = self.world().devices.get_mut(&self::address(address)) {
            device.connected = connected;
        }
    }

    /// 次に session を止め終えた後、bluetoothd が動かなくなる ([`Self::set_bluetoothd_available`] の false)。
    pub fn stop_bluetoothd_after_next_stopping(&self) {
        self.world().bluetoothd_stops_after_stopping = true;
    }

    /// 次の bluetoothd への問い合わせだけが失敗する (bluetoothd が一時的に応答しない)。
    pub fn fail_next_query(&self) {
        self.world().next_query_fails = true;
    }

    pub fn set_bluetoothd_available(&self, available: bool) {
        self.world().bluetoothd_available = available;
    }

    pub fn set_bluetoothd_hangs(&self, hangs: bool) {
        self.world().bluetoothd_hangs = hangs;
    }

    pub fn set_adapter_available(&self, available: bool) {
        self.world().adapter_available = available;
    }

    pub fn set_adapter_resettable(&self, resettable: bool) {
        self.world().adapter_resettable = resettable;
    }

    pub fn set_adapter_reset_fails(&self, fails: bool) {
        self.world().adapter_reset_fails = fails;
    }

    /// 次にリセットしたアダプタは、driver が firmware を読み込み直せず、もう一度リセットするまで BlueZ に現れない。
    pub fn lose_adapter_on_next_reset(&self) {
        self.world().next_reset_loses_adapter = true;
    }

    pub fn adapter_resets(&self) -> usize {
        self.world().adapter_resets
    }

    pub fn set_agent_fails(&self, fails: bool) {
        self.world().agent_fails = fails;
    }
}

impl Bluetooth for Switches {
    fn objects(&self) -> Result<BluezObjects, AdapterUnavailableError> {
        let (available, hangs, connecting) = {
            let mut world = self.world();
            world.queries += 1;
            let fails = std::mem::take(&mut world.next_query_fails);
            (
                world.bluetoothd_available && !fails,
                world.bluetoothd_hangs,
                world.connects_during_query.take(),
            )
        };
        if let Some(address) = connecting {
            self.connect(address);
        }
        if !available {
            return Err(AdapterUnavailableError(
                "org.freedesktop.DBus.Error.ServiceUnknown: bluetoothd is not running".to_owned(),
            ));
        }
        if hangs {
            thread::sleep(BLUETOOTHD_TIMEOUT);
            return Err(AdapterUnavailableError("bluetoothd does not answer".to_owned()));
        }
        let world = self.world();
        Ok(BluezObjects {
            adapters: if world.adapter_available {
                vec![Adapter {
                    path: ADAPTER_PATH.to_owned(),
                    address: address(ADAPTER_ADDRESS),
                }]
            } else {
                Vec::new()
            },
            devices: world
                .devices
                .iter()
                .map(|(address, flags)| Device {
                    address: *address,
                    paired: flags.paired,
                    bonded: flags.bonded,
                    connected: flags.connected,
                })
                .collect(),
        })
    }

    fn register_agent(&self) -> Result<(), AdapterUnavailableError> {
        if self.world().agent_fails {
            return Err(AdapterUnavailableError("org.bluez.Error.Failed".to_owned()));
        }
        Ok(())
    }

    fn disconnect(&self, _adapter_index: u16, address: Address) -> Result<(), AdapterUnavailableError> {
        if let Some(device) = self.world().devices.get_mut(&address) {
            device.connected = false;
        }
        Ok(())
    }

    fn check_adapter_reset(&self, _adapter: &Adapter) -> Result<(), AdapterUnavailableError> {
        if !self.world().adapter_resettable {
            return Err(AdapterUnavailableError(ADAPTER_NOT_RESETTABLE.to_owned()));
        }
        Ok(())
    }

    fn reset_adapter(&self, _adapter: &Adapter) -> Result<(), AdapterUnavailableError> {
        let mut world = self.world();
        world.adapter_resets += 1;
        if world.adapter_reset_fails {
            return Err(AdapterUnavailableError("cannot reset the Bluetooth adapter".to_owned()));
        }
        let lost = std::mem::take(&mut world.next_reset_loses_adapter);
        world.adapter_available = !lost;
        Ok(())
    }

    /// 偽の Switch は認証を求めないので、受け取った link key は使わない。
    fn load_link_key(
        &self,
        _adapter_index: u16,
        _address: Address,
        _key: &LinkKey,
    ) -> Result<(), AdapterUnavailableError> {
        Ok(())
    }

    fn link_key_events(&self) -> io::Result<Box<dyn LinkKeyEvents>> {
        Ok(Box::new(NoLinkKeyEvents))
    }

    fn start_session(&self, _adapter: &Adapter, target: SessionTarget) -> io::Result<Box<dyn Session>> {
        let mut world = self.world();
        world.created.push(match target {
            SessionTarget::Reconnect(address) => Some(address),
            SessionTarget::Listen(_) | SessionTarget::AnySwitch => None,
        });
        let mut state = SessionState::initializing();
        // session は、再接続の相手があればこちらから接続し、無ければ待ち受ける
        state.phase = if matches!(target, SessionTarget::Reconnect(_)) {
            SessionPhase::Reconnecting
        } else {
            SessionPhase::Connecting
        };
        let state = Arc::new(Mutex::new(state));
        match world.next_start.take() {
            None => {}
            Some(Start::Fails(error)) => state.lock().expect("not poisoned").phase = SessionPhase::Crashed(error),
            Some(Start::ConnectsWhileInitializing) => {
                state.lock().expect("not poisoned").phase = SessionPhase::Initializing;
                let state = Arc::clone(&state);
                thread::spawn(move || {
                    thread::sleep(Duration::from_millis(200));
                    let mut state = state.lock().expect("not poisoned");
                    state.reconnect_accepted = true;
                    state.phase = SessionPhase::Connected;
                    state.player = Some(1);
                });
            }
        }
        world.sessions.push(FakeSession {
            state: Arc::clone(&state),
            target: target.address(),
            stopped: false,
        });
        let index = world.sessions.len() - 1;
        Ok(Box::new(FakeSessionHandle {
            switches: self.clone(),
            index,
            state,
        }))
    }
}

impl Clock for Switches {
    fn now(&self) -> Duration {
        self.world().now
    }

    fn sleep(&self, duration: Duration) {
        self.world().now += duration;
    }
}

struct FakeSessionHandle {
    switches: Switches,
    index: usize,
    state: Arc<Mutex<SessionState>>,
}

impl Session for FakeSessionHandle {
    fn state(&self) -> SessionState {
        self.state.lock().expect("not poisoned").clone()
    }

    fn send(&self, command: SessionCommand) {
        self.switches.world().sent.push(command);
    }

    fn stop(self: Box<Self>) -> SessionState {
        let connecting = self.switches.world().connects_while_stopping.take();
        if let Some(address) = connecting {
            self.switches.connect_session(self.index, address);
        }
        let mut world = self.switches.world();
        world.sessions[self.index].stopped = true;
        if std::mem::take(&mut world.bluetoothd_stops_after_stopping) {
            world.bluetoothd_available = false;
        }
        drop(world);
        self.state()
    }
}

/// kernel は link key の変化を知らせない。受け取りをやめるまで待ってから終わる。
struct NoLinkKeyEvents;

impl LinkKeyEvents for NoLinkKeyEvents {
    fn next(&mut self, closing: &AtomicBool) -> io::Result<Option<LinkKeyEvent>> {
        while !closing.load(Ordering::SeqCst) {
            thread::sleep(Duration::from_millis(20));
        }
        Ok(None)
    }
}

/// テストの間だけある directory。
pub struct TempDir(PathBuf);

impl TempDir {
    pub fn new() -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "switch2-controller-api-test-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::create_dir_all(&path).expect("cannot create a temporary directory");
        Self(path)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// systemd の、通知 (sd_notify) を受け取る側。閉じるまで受け取り続ける (受け取られない通知が溜まると、API の送信が待たされる)。
pub struct FakeSystemd {
    path: PathBuf,
    received: Arc<Mutex<Vec<String>>>,
    closed: Arc<AtomicBool>,
    receiver: Option<JoinHandle<()>>,
}

impl FakeSystemd {
    pub fn new(directory: &Path) -> Self {
        let path = directory.join("notify");
        let socket = UnixDatagram::bind(&path).expect("cannot bind the notification socket");
        socket
            .set_read_timeout(Some(Duration::from_millis(100)))
            .expect("cannot set the timeout");
        let received = Arc::new(Mutex::new(Vec::new()));
        let closed = Arc::new(AtomicBool::new(false));
        let reader = {
            let received = Arc::clone(&received);
            let closed = Arc::clone(&closed);
            thread::spawn(move || {
                let mut buffer = [0; 4096];
                while !closed.load(Ordering::SeqCst) {
                    if let Ok(length) = socket.recv(&mut buffer) {
                        received
                            .lock()
                            .expect("not poisoned")
                            .push(String::from_utf8_lossy(&buffer[..length]).into_owned());
                    }
                }
            })
        };
        Self {
            path,
            received,
            closed,
            receiver: Some(reader),
        }
    }

    pub fn notifier(&self) -> Notifier {
        Notifier::to_path(&self.path).expect("a socket path")
    }

    /// API が送り、まだ取り出していない通知を、送られた順に取り出す。
    pub fn take_notifications(&self) -> Vec<String> {
        std::mem::take(&mut self.received.lock().expect("not poisoned"))
    }

    /// 受け取りをやめて socket を消す。この後、API の送信は失敗する。
    pub fn close(&mut self) {
        self.closed.store(true, Ordering::SeqCst);
        if let Some(receiver) = self.receiver.take() {
            receiver.join().expect("the receiver does not panic");
        }
        let _ = std::fs::remove_file(&self.path);
    }
}

impl Drop for FakeSystemd {
    fn drop(&mut self) {
        self.close();
    }
}

/// API の設定のうち、テストが変えるもの。
#[derive(Clone)]
pub struct Options {
    pub switch_address: Option<&'static str>,
    pub retry_interval: u64,
    pub allowed_hosts: Vec<String>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            switch_address: None,
            retry_interval: RETRY_INTERVAL,
            allowed_hosts: Vec::new(),
        }
    }
}

/// 偽物と state directory と systemd を持ち、API を起動する。続けて起動すると、API が起動し直したときを確かめられる。
pub struct TestApi {
    pub switches: Switches,
    pub systemd: FakeSystemd,
    state: TempDir,
    _systemd_directory: TempDir,
}

impl TestApi {
    pub fn new() -> Self {
        let systemd_directory = TempDir::new();
        let state = TempDir::new();
        let state_directory = state.path().join("state");
        std::fs::create_dir(&state_directory).expect("cannot create the state directory");
        Self {
            switches: Switches::default(),
            systemd: FakeSystemd::new(systemd_directory.path()),
            state,
            _systemd_directory: systemd_directory,
        }
    }

    pub fn state_directory(&self) -> PathBuf {
        self.state.path().join("state")
    }

    /// 既定の設定で API を起動する。
    pub fn start(&self) -> Client {
        self.start_with(Options::default())
    }

    pub fn start_with(&self, options: Options) -> Client {
        self.try_start(options).expect("the API starts")
    }

    pub fn try_start(&self, options: Options) -> Result<Client, StartError> {
        Client::start(
            &self.switches,
            Some(&self.state_directory()),
            self.systemd.notifier(),
            options,
        )
    }

    /// ペアリングで Switch 2 と接続した API。偽の MGMT は link key を知らせないので、API は対象の key を持たない。
    pub fn start_connected(&self) -> Client {
        let client = self.start();
        pair_with_switch_2(&client, &self.switches);
        client
    }
}

pub fn pair_with_switch_2(client: &Client, switches: &Switches) {
    assert_eq!(client.post("/api/pair").status, StatusCode::ACCEPTED);
    switches.connect(PAIRED_SWITCH);
    wait_until(|| client.status()["switch_address"] == PAIRED_SWITCH);
}

/// 新しい偽物・既定の設定・state directory で API を起動し、`test` に渡す。systemd の下では動かさない (入力の検査は
/// systemd への通知に関わらない)。生成した入力ごとに、前の入力が残した状態の無い API を使うためのもの。
pub fn with_fresh_api<T>(options: Options, test: impl FnOnce(&Client, &Switches) -> T) -> T {
    let switches = Switches::default();
    let state = TempDir::new();
    let client = Client::start(&switches, Some(state.path()), Notifier::default(), options).expect("the API starts");
    test(&client, &switches)
}

/// [`with_fresh_api`] と同じく新しい API を、ペアリングで Switch 2 と接続してから `test` に渡す。
pub fn with_connected_api<T>(test: impl FnOnce(&Client, &Switches) -> T) -> T {
    with_fresh_api(Options::default(), |client, switches| {
        pair_with_switch_2(client, switches);
        test(client, switches)
    })
}

/// HTTP の応答。
pub struct Reply {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: Bytes,
}

impl Reply {
    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body).expect("the body is JSON")
    }
}

/// 動いている API。drop すると止まる (Controller の close)。
pub struct Client {
    controller: Arc<Controller>,
    router: Router,
    runtime: tokio::runtime::Runtime,
}

impl Client {
    fn start(
        switches: &Switches,
        state_directory: Option<&Path>,
        notifier: Notifier,
        options: Options,
    ) -> Result<Self, StartError> {
        let settings = Settings {
            switch_address: options.switch_address.map(address),
            retry_interval: Duration::from_secs(options.retry_interval),
            state_directory: state_directory.map(Path::to_path_buf),
            allowed_hosts: options.allowed_hosts.into_iter().collect(),
            ..Settings::default()
        };
        let controller = Controller::new(
            Arc::new(switches.clone()),
            Arc::new(switches.clone()),
            notifier,
            settings.switch_address,
            settings.retry_interval,
            settings.state_directory.as_deref(),
        )?;
        controller.start();
        let router = app::router(Arc::clone(&controller), Arc::new(settings), Path::new("/nonexistent"));
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("cannot build the runtime");
        Ok(Self {
            controller,
            router,
            runtime,
        })
    }

    pub fn request(&self, request: Request<Body>) -> Reply {
        self.runtime.block_on(async {
            let response = self.router.clone().oneshot(request).await.expect("the router answers");
            let (parts, body) = response.into_parts();
            Reply {
                status: parts.status,
                headers: parts.headers,
                body: body.collect().await.expect("the body is read").to_bytes(),
            }
        })
    }

    fn build(method: Method, path: &str, headers: &[(&str, &str)], body: Body) -> Request<Body> {
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header("host", "127.0.0.1:8000");
        for (name, value) in headers {
            request.headers_mut().expect("a valid request").insert(
                axum::http::HeaderName::from_bytes(name.as_bytes()).expect("a header name"),
                axum::http::HeaderValue::from_str(value).expect("a header value"),
            );
        }
        request.body(body).expect("a valid request")
    }

    pub fn get(&self, path: &str) -> Reply {
        self.get_with(path, &[])
    }

    pub fn get_with(&self, path: &str, headers: &[(&str, &str)]) -> Reply {
        self.request(Self::build(Method::GET, path, headers, Body::empty()))
    }

    pub fn post(&self, path: &str) -> Reply {
        self.post_with(path, &[], Body::empty())
    }

    pub fn post_json(&self, path: &str, json: &Value) -> Reply {
        self.post_with(
            path,
            &[("content-type", "application/json")],
            Body::from(json.to_string()),
        )
    }

    pub fn post_with(&self, path: &str, headers: &[(&str, &str)], body: Body) -> Reply {
        self.request(Self::build(Method::POST, path, headers, body))
    }

    pub fn status(&self) -> Value {
        let reply = self.get("/api/status");
        assert_eq!(reply.status, StatusCode::OK);
        reply.json()
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        self.controller.close();
    }
}

/// `condition` が成り立つまで待つ。Controller は Switch の状態を 1 秒ごとに見る。
pub fn wait_until(mut condition: impl FnMut() -> bool) {
    let timeout = Duration::from_secs(10);
    let deadline = Instant::now() + timeout;
    while !condition() {
        assert!(
            Instant::now() < deadline,
            "the condition did not hold within {timeout:?}"
        );
        thread::sleep(Duration::from_millis(50));
    }
}

/// 呼んだ後に Controller が Switch の状態を見始め、見終えるまで待つ。
///
/// Controller は状態を見るたびに systemd へ WATCHDOG=1 を送る。呼んだときに途中だった周期の通知を除くため、2 回目を待つ。
pub fn wait_for_one_check(systemd: &FakeSystemd) {
    systemd.take_notifications();
    let mut watchdogs = 0;
    wait_until(|| {
        watchdogs += systemd
            .take_notifications()
            .iter()
            .filter(|n| *n == "WATCHDOG=1")
            .count();
        watchdogs >= 2
    });
}

/// 押している入力 (macro に書く名前) と秒数で表した、実行する行。
pub type ExecutedStep = (BTreeSet<String>, f64);

pub fn released(seconds: f64) -> ExecutedStep {
    (BTreeSet::new(), seconds)
}

pub fn pressed(names: &[&str], seconds: f64) -> ExecutedStep {
    (names.iter().map(|name| (*name).to_owned()).collect(), seconds)
}

/// session に送った順の命令を積み、実行する行。入力を止める命令は、それまでに積んだ入力を捨て、離して待つ行を積む
/// (README「入力」の /api/clear)。
pub fn executed_steps(sent: &[SessionCommand]) -> Vec<ExecutedStep> {
    let mut queued: Vec<Macro> = Vec::new();
    for command in sent {
        match command {
            SessionCommand::Input { input, .. } => queued.push(input.clone()),
            SessionCommand::Clear { .. } => queued = vec![Macro::release()],
        }
    }
    queued
        .iter()
        .flat_map(Macro::steps)
        .map(|step| (step.inputs.iter().map(ToString::to_string).collect(), step.seconds))
        .collect()
}
