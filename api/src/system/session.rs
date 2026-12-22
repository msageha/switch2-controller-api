//! Switch と HID で話す controller の session: アダプタを Pro Controller として設定し、Switch と接続して、入力の report を
//! 送る。Switch が player 番号を決めた後に切断を検知すると session を終える (再接続は、前の接続の後始末と link key の復元を行う
//! controller が作り直して行う)。

use std::collections::HashMap;
use std::convert::Infallible;
use std::mem;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use tracing::{debug, error, info, warn};
use zbus::Variant;

use crate::bluetooth::{
    Adapter, Address, Clock, Session, SessionCommand, SessionPhase, SessionState, SessionTarget, SystemClock,
};
use crate::input_macro::CYCLES_PER_SECOND;
use crate::metrics::{self, ReconnectResult};
use crate::system::dbus::Bus;
use crate::system::input::InputQueue;
use crate::system::protocol::{Protocol, REPORT_SIZE, is_subcommand_reply};
use crate::system::socket::{HCI_CHANNEL_RAW, HciSocket, L2capSocket, WaitError};

/// HID の control channel と interrupt channel の L2CAP の PSM
const CONTROL_PSM: u16 = 17;
const INTERRUPT_PSM: u16 = 19;
/// Switch が HID の 2 本をつないでから、handshake (Switch が player 番号と振動を設定すると終わる) を終えるまでの期限。
/// 通常は数秒で済む
const HANDSHAKE_TIMEOUT: Duration = Duration::from_mins(1);
/// session の D-Bus の呼び出しの期限
const DBUS_TIMEOUT: Duration = Duration::from_secs(10);
/// 待ち受けの間に、接続と切断を繰り返す機器を探す間隔
const DEVICE_CHECK_INTERVAL: Duration = Duration::from_millis(100);
/// Pro Controller の SDP の record。Switch は HID の service と、この report descriptor を読む
const SDP_RECORD: &str = include_str!("sdp-record.xml");
const SDP_UUID: &str = "00001000-0000-1000-8000-00805f9b34fb";
const SDP_RECORD_PATH: &str = "/switch2_controller_api/controller";
/// 周辺機器の class: gamepad
const GAMEPAD_CLASS: [u8; 3] = [0x08, 0x25, 0x00];

struct Shared {
    state: Mutex<SessionState>,
    commands: Mutex<Vec<SessionCommand>>,
    stop: AtomicBool,
}

impl Shared {
    fn update(&self, change: impl FnOnce(&mut SessionState)) {
        change(&mut self.state.lock().unwrap_or_else(PoisonError::into_inner));
    }
}

/// Switch との HID の接続。control channel は使わないが、閉じると Switch が接続を切るので、接続の間持つ。
struct HidConnection {
    interrupt: L2capSocket,
    _control: L2capSocket,
}

/// session の thread と、API との間で共有する状態。
pub struct SystemSession {
    shared: Arc<Shared>,
    thread: JoinHandle<()>,
}

impl SystemSession {
    pub fn start(adapter: Adapter, target: SessionTarget) -> std::io::Result<Self> {
        let shared = Arc::new(Shared {
            state: Mutex::new(SessionState::initializing()),
            commands: Mutex::new(Vec::new()),
            stop: AtomicBool::new(false),
        });
        let thread_shared = Arc::clone(&shared);
        let thread = thread::Builder::new()
            .name("session".to_owned())
            .spawn(move || run(&thread_shared, adapter, target))?;
        Ok(Self { shared, thread })
    }
}

impl Session for SystemSession {
    fn state(&self) -> SessionState {
        self.shared.state.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    fn send(&self, command: SessionCommand) {
        self.shared
            .commands
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(command);
    }

    fn stop(self: Box<Self>) -> SessionState {
        self.shared.stop.store(true, Ordering::SeqCst);
        // socket と sleep の待ちは止める指示を 100 ms ごとに見る。D-Bus の呼び出しの途中なら、その応答か期限まで待つ
        let Self { shared, thread } = *self;
        let _ = thread.join();
        shared.state.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

/// session を止めた理由。
enum Failure {
    /// 止める指示を受けた
    Stopped,
    /// 接続を作り直せば続けられる失敗 (Switch が接続を切った等)
    Connection(std::io::Error),
    /// session を続けられない失敗。理由を /api/status の error に出す
    Fatal(String),
}

impl From<WaitError> for Failure {
    fn from(error: WaitError) -> Self {
        match error {
            WaitError::Stopped => Self::Stopped,
            WaitError::Io(error) => Self::Connection(error),
        }
    }
}

impl From<std::io::Error> for Failure {
    fn from(error: std::io::Error) -> Self {
        Self::Connection(error)
    }
}

fn dbus_failure(action: &str) -> impl FnOnce(zbus::Error) -> Failure {
    move |error| Failure::Fatal(format!("cannot {action}: {error}"))
}

fn run(shared: &Arc<Shared>, adapter: Adapter, target: SessionTarget) {
    let result = catch_unwind(AssertUnwindSafe(|| Server::new(shared, adapter, target)?.run(target)));
    let reason = match result {
        Ok(Ok(()) | Err(Failure::Stopped)) => return,
        Ok(Err(Failure::Fatal(reason))) => reason,
        Ok(Err(Failure::Connection(error))) => error.to_string(),
        Err(panic) => {
            let message = panic
                .downcast_ref::<&str>()
                .map(ToString::to_string)
                .or_else(|| panic.downcast_ref::<String>().cloned())
                .unwrap_or_default();
            format!("the controller session panicked: {message}")
        }
    };
    error!("controller session failed: {reason}");
    metrics::count_crash();
    shared.update(|state| state.phase = SessionPhase::Crashed(reason));
}

/// 1 つの session の、Switch との接続と入力。
struct Server<'a> {
    shared: &'a Shared,
    adapter: Adapter,
    bus: Bus,
    protocol: Protocol,
    input: InputQueue,
    /// 待ち受けで接続を受ける Switch。None (ペアリングの待ち受け) なら、どの Switch も受ける
    target: Option<Address>,
    /// 結果を数えていない、こちらからの再接続の試行の相手。試行は 1 回の結果だけを数える
    reconnecting: Option<Address>,
}

impl Drop for Server<'_> {
    fn drop(&mut self) {
        // 結果を数える前に session が終わるのは、試行の途中の panic だけ。run がその panic を crashed にする
        if self.reconnecting.is_some() {
            metrics::count_reconnect_attempt(ReconnectResult::Crashed);
        }
    }
}

impl<'a> Server<'a> {
    fn new(shared: &'a Shared, adapter: Adapter, target: SessionTarget) -> Result<Self, Failure> {
        let bus = Bus::system(DBUS_TIMEOUT).map_err(dbus_failure("connect to D-Bus"))?;
        Ok(Self {
            shared,
            protocol: Protocol::new(adapter.address),
            adapter,
            bus,
            input: InputQueue::default(),
            target: target.address(),
            reconnecting: None,
        })
    }

    fn stop(&self) -> &AtomicBool {
        &self.shared.stop
    }

    fn run(mut self, target: SessionTarget) -> Result<(), Failure> {
        self.setup()?;
        let (failure, peer) = match target {
            SessionTarget::Reconnect(address) => {
                // こちらからの接続は、Switch が決めた player 番号を API に見せる (API が connected にする) までは試行の途中。
                // それまでに切られたとき (接続の直後に切る等) も試行の失敗として、待ち受けに移り、本体からの接続を待つ
                let Err(failure) = self
                    .reconnect(address)
                    .and_then(|connection| self.send_reports(&connection));
                // Switch が player 番号を決めていれば、send_reports が試行を connected として数え終えている
                let player_assigned = self.reconnecting.take().is_none();
                let failure = match failure {
                    Failure::Connection(error) if !player_assigned => {
                        if self
                            .shared
                            .state
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .reconnect_accepted
                        {
                            warn!(
                                "cannot reconnect to {address} after it accepted the connection: {error}; waiting for \
                                 it to connect"
                            );
                            metrics::count_reconnect_attempt(ReconnectResult::Dropped);
                        } else {
                            warn!("cannot reconnect to {address}: {error}; waiting for it to connect");
                            metrics::count_reconnect_attempt(ReconnectResult::NotAccepted);
                        }
                        // 待ち受けは再接続の対象だけを受ける
                        let (connection, _) = self.connect()?;
                        // 待ち受けに接続し直した Switch は、L と R を押すまで入力を受け付けない
                        self.input.press_l_and_r();
                        let Err(failure) = self.send_reports(&connection);
                        failure
                    }
                    // 理由は run が journal に残す
                    Failure::Fatal(_) if !player_assigned => {
                        metrics::count_reconnect_attempt(ReconnectResult::Crashed);
                        failure
                    }
                    Failure::Stopped if !player_assigned => {
                        info!("stopped reconnecting to {address} before it finished");
                        metrics::count_reconnect_attempt(ReconnectResult::Stopped);
                        failure
                    }
                    failure => failure,
                };
                (failure, address)
            }
            SessionTarget::Listen(_) | SessionTarget::AnySwitch => {
                let (connection, peer) = self.connect()?;
                let Err(failure) = self.send_reports(&connection);
                (failure, peer)
            }
        };
        // 接続した後に、Switch がスリープや切断で接続を切った。前の接続の後始末と link key の復元が要るので、session の中では
        // 接続し直さず、controller に作り直させる
        let Failure::Connection(error) = failure else {
            return Err(failure);
        };
        info!("lost the connection to {peer}: {error}");
        self.shared.update(|state| state.phase = SessionPhase::Disconnected);
        Ok(())
    }

    /// アダプタを Pro Controller として見つけられ、ペアリングできるようにする。
    fn setup(&self) -> Result<(), Failure> {
        let set = |name: &str, value: Variant<'_>| {
            self.bus
                .set_adapter_property(&self.adapter, name, value)
                .map_err(dbus_failure(&format!("set the adapter property {name}")))
        };
        set("Powered", true.into())?;
        set("Pairable", true.into())?;
        set("PairableTimeout", 0u32.into())?;
        // Switch が接続するまで見つけられるようにしておく。Switch 2 のペアリングの画面は長く開いていることがある
        set("DiscoverableTimeout", 0u32.into())?;
        set("Alias", "Pro Controller".into())?;
        let options = HashMap::from([
            ("ServiceRecord", Variant::from(SDP_RECORD)),
            ("Role", Variant::from("server")),
            ("RequireAuthentication", Variant::from(false)),
            ("RequireAuthorization", Variant::from(false)),
            ("AutoConnect", Variant::from(true)),
        ]);
        // 前の session が登録した record が残っていれば、そのまま使う
        if let Err(error) = self.bus.register_profile(SDP_RECORD_PATH, SDP_UUID, options) {
            debug!("cannot register the SDP record: {error}");
        }
        Ok(())
    }

    /// Switch からの接続を待ち受け、handshake を終えるまで続ける。待ち受けを作れない失敗は session を止める。
    fn connect(&mut self) -> Result<(HidConnection, Address), Failure> {
        loop {
            match self.listen_once() {
                Ok(connection) => return Ok(connection),
                // Switch が接続の途中で切った等。待ち受けを作り直す
                Err(Failure::Connection(error)) => warn!("the connection from a Switch failed: {error}"),
                Err(failure) => return Err(failure),
            }
        }
    }

    fn listen_once(&mut self) -> Result<(HidConnection, Address), Failure> {
        self.shared.update(|state| state.phase = SessionPhase::Connecting);
        // handshake の途中で切れた接続の player 番号等を、次に接続してきた Switch の handshake に持ち越さない
        self.protocol = Protocol::new(self.adapter.address);
        let create =
            || L2capSocket::new().map_err(|error| Failure::Fatal(format!("cannot create a Bluetooth socket: {error}")));
        let mut control = create()?;
        let mut interrupt = create()?;
        // アダプタの address で bind できなければ、全アダプタで bind する
        if control.bind(Some(self.adapter.address), CONTROL_PSM).is_err()
            || interrupt.bind(Some(self.adapter.address), INTERRUPT_PSM).is_err()
        {
            control = create()?;
            interrupt = create()?;
            for (socket, psm) in [(&control, CONTROL_PSM), (&interrupt, INTERRUPT_PSM)] {
                socket
                    .bind(None, psm)
                    .map_err(|error| Failure::Fatal(format!("cannot bind the HID L2CAP PSMs 17 and 19: {error}")))?;
            }
        }
        self.accept(&control, &interrupt)
    }

    fn accept(&mut self, control: &L2capSocket, interrupt: &L2capSocket) -> Result<(HidConnection, Address), Failure> {
        interrupt.listen()?;
        control.listen()?;
        self.bus
            .set_adapter_property(&self.adapter, "Discoverable", Variant::from(true))
            .map_err(dbus_failure("make the adapter discoverable"))?;
        // class は見つけられるようにした後に書く。前後して書くと、BlueZ が既定の class に戻す
        self.write_class()?;
        // 1 本目を受けるまで、接続と切断を繰り返す機器を BlueZ から消す。bluetoothd の応答が遅くても受付と停止を待たせないよう、
        // 別の thread で見る (watching を落とすと終わる)
        let watching = WatchingDevices::start(self.adapter.clone());
        let (itr, peer) = interrupt.accept(self.stop(), || Ok::<(), Failure>(()))??;
        drop(watching);
        itr.minimize_send_buffer()?;
        // 再接続の対象と別の Switch は入力を送る相手ではないので、handshake で待ち受けを塞がないよう、すぐに切る
        if let Some(target) = self.target
            && peer != target
        {
            return Err(Failure::Connection(std::io::Error::other(format!(
                "{peer} connected instead of {target}; disconnecting it"
            ))));
        }
        self.shared.update(|state| {
            state.phase = SessionPhase::Handshaking;
            state.handshakes += 1;
        });
        let accepted_at = Instant::now();
        // HID では Switch が control channel を先につなぐので、interrupt channel を受けた時点で 2 本ともつながっている
        let (control, control_peer) = control.accept(self.stop(), || check_handshake_deadline(accepted_at))??;
        // 2 本は同じ Switch のものでなければ、HID の接続にならない
        if control_peer != peer {
            return Err(Failure::Connection(std::io::Error::other(format!(
                "the HID channels came from different devices ({control_peer} and {peer})"
            ))));
        }
        // Switch の応答を促すため、空の入力の report を送る
        self.protocol.process(None);
        itr.send(&self.protocol.take_report())?;
        self.handshake(&itr, accepted_at)?;
        // ペアリングでは API がこの Switch を再接続の対象にする。connected を書く前に残し、API が connected を見たときには
        // 対象が決まっているようにする
        self.shared.update(|state| {
            state.first_connection.get_or_insert(peer);
        });
        Ok((
            HidConnection {
                interrupt: itr,
                _control: control,
            },
            peer,
        ))
    }

    /// 周辺機器の class を gamepad にする。BlueZ の D-Bus には class を書く手段が無いので、HCI の命令を送る。
    fn write_class(&self) -> Result<(), Failure> {
        // Write Class of Device: OGF 0x03, OCF 0x0024
        let opcode: u16 = (0x03 << 10) | 0x0024;
        let mut packet = vec![0x01];
        packet.extend_from_slice(&opcode.to_le_bytes());
        packet.push(u8::try_from(GAMEPAD_CLASS.len()).expect("the class is 3 bytes"));
        packet.extend_from_slice(&GAMEPAD_CLASS);
        HciSocket::open(self.adapter.index(), HCI_CHANNEL_RAW)
            .and_then(|socket| socket.send(&packet))
            .map_err(|error| Failure::Fatal(format!("cannot set the adapter class: {error}")))
    }

    /// こちらから `address` の Switch へ接続する。handshake は待たない (Switch は前の接続の設定のまま report を受ける)。
    fn reconnect(&mut self, address: Address) -> Result<HidConnection, Failure> {
        self.reconnecting = Some(address);
        self.shared.update(|state| state.phase = SessionPhase::Reconnecting);
        let control = L2capSocket::new()?;
        let interrupt = L2capSocket::new()?;
        for socket in [&control, &interrupt] {
            socket.bind(Some(self.adapter.address), 0)?;
        }
        control.connect(address, CONTROL_PSM, self.stop())?;
        // Switch が接続を受けたかは、channel がつながったことで決める。connect の errno は、断られた (ECONNREFUSED) 場合も、
        // Switch が応答しないまま kernel の L2CAP の接続が時間切れになると同じ値になるので、根拠にしない
        self.shared.update(|state| state.reconnect_accepted = true);
        interrupt.connect(address, INTERRUPT_PSM, self.stop())?;
        interrupt.minimize_send_buffer()?;
        // Switch の応答を促すため、空の入力の report を送る
        self.protocol.process(None);
        interrupt.send(&self.protocol.take_report())?;
        Ok(HidConnection {
            interrupt,
            _control: control,
        })
    }

    /// Switch が player 番号と振動を設定するまで report に応える。待ち受けに Switch が接続した `accepted_at` から
    /// [`HANDSHAKE_TIMEOUT`] を過ぎると session を止める。
    fn handshake(&mut self, interrupt: &L2capSocket, accepted_at: Instant) -> Result<(), Failure> {
        let mut received_first_message = false;
        let mut buffer = [0; REPORT_SIZE];
        // 送れなかった report と、それに応えた Switch の report の長さ。report は subcommand への応答を含みうるので、作り直さずに
        // 送り直す
        let mut unsent: Option<([u8; REPORT_SIZE], usize)> = None;
        loop {
            if self.stop().load(Ordering::SeqCst) {
                return Err(Failure::Stopped);
            }
            check_handshake_deadline(accepted_at)?;
            let (report, reply_length) = if let Some(unsent) = unsent.take() {
                unsent
            } else {
                let reply = interrupt
                    .try_recv(&mut buffer)?
                    .filter(|length| *length > 0)
                    .map(|length| &buffer[..length]);
                received_first_message |= reply.is_some();
                let reply_length = reply.map_or(0, <[u8]>::len);
                self.protocol.process(reply);
                (self.protocol.take_report(), reply_length)
            };
            match interrupt.send(&report) {
                // 送る余地が空くまで、次の周期を待つ
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => unsent = Some((report, reply_length)),
                result => {
                    result?;
                    if reply_length > 45 && self.protocol.vibration_enabled && self.protocol.player.is_some() {
                        return Ok(());
                    }
                }
            }
            // Switch は handshake の間は応答が遅く、15 Hz で応えるとよく進む
            self.sleep(if received_first_message {
                Duration::from_secs(1) / 15
            } else {
                Duration::from_secs(1)
            })?;
        }
    }

    fn sleep(&self, duration: Duration) -> Result<(), Failure> {
        let deadline = Instant::now() + duration;
        while let Some(remaining) = deadline
            .checked_duration_since(Instant::now())
            .filter(|remaining| !remaining.is_zero())
        {
            if self.stop().load(Ordering::SeqCst) {
                return Err(Failure::Stopped);
            }
            thread::sleep(remaining.min(Duration::from_millis(100)));
        }
        Ok(())
    }

    /// Switch と接続したことを API に知らせ、`connection` で、周期ごとに Switch の report に応え、入力の report を送る。
    /// 接続が切れるまで続ける。
    fn send_reports(&mut self, connection: &HidConnection) -> Result<Infallible, Failure> {
        let player = self.protocol.player;
        self.shared.update(|state| {
            state.phase = SessionPhase::Connected;
            state.player = player;
        });
        let mut clock = LoopClock::default();
        // 何も押していないときは、report が変わったときと、接続を保つために 1 秒ごとにだけ送る (「持ちかた/順番を変える」の
        // 画面で送り続けると、Switch の処理が追いつかない)
        let mut cached_report: Option<[u8; REPORT_SIZE - 3]> = None;
        let mut tick: u32 = 1;
        let mut buffer = [0; REPORT_SIZE];
        let mut reported_player = self.protocol.player;
        // 送れなかった subcommand の応答。Switch は応答を待つので、次の周期に送り直す (その間、Switch の次の report は読まない)
        let mut unsent_reply: Option<[u8; REPORT_SIZE]> = None;
        loop {
            clock.wait_next_cycle(self.stop())?;
            self.take_commands();
            if let Some(reply) = unsent_reply.take() {
                self.protocol.restore_reply(reply);
            } else {
                let received = connection.interrupt.try_recv(&mut buffer)?.filter(|length| *length > 0);
                self.protocol.process(received.map(|length| &buffer[..length]));
            }
            if let Some(input) = self.input.start_cycle() {
                self.protocol.set_input(&input);
            }
            let report = self.protocol.take_report();
            let unchanged = cached_report.is_some_and(|cached| cached[..] == report[3..]);
            // subcommand の応答は、前と同じ内容でも Switch が待っているので送る
            if self.input.is_active() || !unchanged || is_subcommand_reply(&report) || tick >= CYCLES_PER_SECOND {
                match connection.interrupt.send(&report) {
                    Ok(()) => {
                        cached_report = Some(report[3..].try_into().expect("the report has a body"));
                        tick = 0;
                    }
                    // 送る余地が無い。入力の行を進めずに、次の周期にその周期の入力を送り直す
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        unsent_reply = is_subcommand_reply(&report).then_some(report);
                        continue;
                    }
                    Err(error) => return Err(error.into()),
                }
            }
            // 行の終わりと完了は、この周期の入力を送れた (前と同じ report で、送らなくてよかった) 後に決める
            let finished = self.input.finish_cycle();
            let player = self.protocol.player;
            if finished.is_some() || player != reported_player {
                reported_player = player;
                let finished_at = SystemClock.now();
                self.shared.update(|state| {
                    state.player = player;
                    if let Some(id) = finished {
                        state.finished_input = Some((id, finished_at));
                    }
                });
                // こちらからの再接続は、Switch が player 番号を決めて API が connected にしたときに通ったとする
                if player.is_some()
                    && let Some(address) = self.reconnecting.take()
                {
                    info!("reconnected to {address}");
                    metrics::count_reconnect_attempt(ReconnectResult::Connected);
                }
            }
            tick += 1;
        }
    }

    /// 受け取った命令を入力の列に積む。
    fn take_commands(&mut self) {
        let commands = mem::take(&mut *self.shared.commands.lock().unwrap_or_else(PoisonError::into_inner));
        for command in commands {
            match command {
                SessionCommand::Input { id, input } => self.input.push(id, input),
                SessionCommand::Clear { id } => self.input.clear(id),
            }
        }
    }
}

/// 待ち受けに Switch が接続した `accepted_at` から [`HANDSHAKE_TIMEOUT`] を過ぎていれば、session を止める失敗。
fn check_handshake_deadline(accepted_at: Instant) -> Result<(), Failure> {
    if accepted_at.elapsed() > HANDSHAKE_TIMEOUT {
        return Err(Failure::Fatal(format!(
            "the Switch connected, but the connection did not finish within {}s",
            HANDSHAKE_TIMEOUT.as_secs()
        )));
    }
    Ok(())
}

/// 待ち受けの間に、接続と切断を 2 回繰り返した機器を BlueZ から消す thread。接続に問題があるときに起き、機器を消すと直る。
/// 落とすと、thread は次の確認の前に終わる (待たない)。
struct WatchingDevices(Arc<AtomicBool>);

impl WatchingDevices {
    fn start(adapter: Adapter) -> Self {
        let watching = Arc::new(AtomicBool::new(true));
        let thread_watching = Arc::clone(&watching);
        let spawned = thread::Builder::new().name("device-watch".to_owned()).spawn(move || {
            // 機器を消すのは接続の問題を直す補助なので、bluetoothd に問い合わせられなくても待ち受けは続ける
            let bus = match Bus::system(DBUS_TIMEOUT) {
                Ok(bus) => bus,
                Err(error) => {
                    warn!("cannot watch the connected Bluetooth devices: {error}");
                    return;
                }
            };
            let mut devices = DeviceResetter::default();
            while thread_watching.load(Ordering::SeqCst) {
                devices.check(&bus, &adapter, &thread_watching);
                thread::sleep(DEVICE_CHECK_INTERVAL);
            }
        });
        if let Err(error) = spawned {
            warn!("cannot start watching the connected Bluetooth devices: {error}");
        }
        Self(watching)
    }
}

impl Drop for WatchingDevices {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

#[derive(Default)]
struct DeviceResetter {
    connected: Vec<String>,
    disconnections: HashMap<String, u32>,
}

impl DeviceResetter {
    /// `watching` が落ちていれば、機器を消さない。問い合わせを待つ間に session が終わり、Switch が次の session に接続して
    /// いることがある。
    fn check(&mut self, bus: &Bus, adapter: &Adapter, watching: &AtomicBool) {
        let paths = match bus.connected_device_paths() {
            Ok(paths) => paths,
            Err(error) => {
                debug!("cannot read the connected Bluetooth devices: {error}");
                return;
            }
        };
        for path in &paths {
            if !self.connected.contains(path) {
                self.connected.push(path.clone());
            }
        }
        let disconnected: Vec<String> = self
            .connected
            .iter()
            .filter(|path| !paths.contains(path))
            .cloned()
            .collect();
        self.connected.retain(|path| paths.contains(path));
        for path in disconnected {
            *self.disconnections.entry(path).or_default() += 1;
        }
        for (path, count) in &mut self.disconnections {
            // D-Bus の応答を待つたびに見直す
            if !watching.load(Ordering::SeqCst) {
                return;
            }
            if *count >= 2 {
                info!("removing {path}, which connected and disconnected twice");
                if let Err(error) = bus.remove_device(adapter, path) {
                    warn!("cannot remove {path}: {error}");
                }
                *count = 0;
            }
        }
    }
}

/// 周期を、ずれの溜まらない時刻 (始めた時刻から周期の整数倍) に合わせる。
#[derive(Default)]
struct LoopClock {
    epoch: Option<Instant>,
    ticks: u64,
}

impl LoopClock {
    fn wait_next_cycle(&mut self, stop: &AtomicBool) -> Result<(), Failure> {
        if stop.load(Ordering::SeqCst) {
            return Err(Failure::Stopped);
        }
        let now = Instant::now();
        let Some(epoch) = self.epoch else {
            self.epoch = Some(now);
            return Ok(());
        };
        self.ticks += 1;
        let period = Duration::from_secs(1) / CYCLES_PER_SECOND;
        let deadline = epoch + Duration::from_nanos(self.ticks * 1_000_000_000 / u64::from(CYCLES_PER_SECOND));
        // スリープや長い遅れの後に、遅れた分の report をまとめて送らない
        if now.saturating_duration_since(deadline) >= period {
            self.epoch = Some(now);
            self.ticks = 0;
            return Ok(());
        }
        if let Some(remaining) = deadline.checked_duration_since(now) {
            thread::sleep(remaining);
        }
        Ok(())
    }
}
