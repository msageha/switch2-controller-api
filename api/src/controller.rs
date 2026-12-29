//! Pro Controller として Switch 2 に接続し、接続を保ち、入力を送る。

use std::collections::{HashMap, VecDeque};
use std::fmt::Write as _;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use rand::RngExt;
use serde::Serialize;
use tracing::{error, info, warn};
use utoipa::ToSchema;

use crate::bluetooth::{
    Adapter, Address, Bluetooth, Clock, LinkKey, LinkKeyEvent, LinkKeyEvents, Session, SessionCommand, SessionPhase,
    SessionState, SessionTarget,
};
use crate::bluez::{self, BluetoothStatus};
use crate::errors::{AdapterUnavailableError, RequestError};
use crate::input_macro::{CYCLES_PER_SECOND, Macro};
use crate::saved_target::{PairedKey, SavedMode, SavedTarget, SavedTargetFile, UnreadableTargetError};
use crate::settings::MIN_RETRY_INTERVAL;
use crate::systemd::Notifier;

/// こちらからの再接続は L2CAP の 2 本を順に張り、kernel は応答の無い L2CAP の接続を 40 秒で打ち切る (L2CAP_CONN_TIMEOUT)。
/// 接続した後に Switch が handshake をしないときの待ちには期限が無い。1 回分 (2 本分) より長く reconnecting が続いたら、
/// 止まったものとして controller を作り直す
const RECONNECTING_TIMEOUT: Duration = Duration::from_secs(90);
/// こちらが接続を切った直後にこちらから接続すると、Switch は central になる role switch に失敗し、接続を切る。接続は API が
/// 切るほか、kernel も session が終わった後に切る (起動し直す前の API の controller を含む) ので、切った時刻は分からない。
/// こちらから接続するときは毎回、接続が無いことを確かめてからこの時間を待つ
const DELAY_AFTER_DISCONNECT: Duration = Duration::from_secs(2);
/// 実行を待つ入力がこの周期の数 (60 秒分) を超えている間は、新しい入力を受け付けない。実行より速く送り続けると、入力が
/// 遅れ続け、溜まった入力の memory が増え続ける。1 つの入力はこれより長くてよい
const MAX_PENDING_INPUT_CYCLES: u64 = 60 * CYCLES_PER_SECOND as u64;
/// session が作り始め (initializing) を抜けるのを見る間隔
const SESSION_START_POLL: Duration = Duration::from_millis(33);
/// 再接続の対象とこの時間つながらなければ、アダプタが不調になったものとして USB でリセットする。スリープ中の Switch とも
/// つながらず、不調と見分けられないので、長めに待つ
const ADAPTER_RESET_DELAY: Duration = Duration::from_mins(10);
/// こちらからの再接続がこの時間 [`ReconnectResult::Dropped`] で終わり続ければ、アダプタをリセットする。Switch は起きていて、
/// アダプタが不調でなければ数回の試行で通るので、[`ADAPTER_RESET_DELAY`] より短くする
const DROPPED_ADAPTER_RESET_DELAY: Duration = Duration::from_mins(2);
const MAX_ADAPTER_RESET_DELAY: Duration = Duration::from_hours(3);

/// Switch との接続の状態。
///
/// - disconnected: controller が無い (再接続の対象が無い、mode が stopped、作るのに失敗した後、起動の直後の最初の確認の前)
///   か、Switch との接続が切れて controller が止まった (Switch のスリープ等)。mode が pairing か、reconnect で再接続の対象が
///   あれば、RETRY_INTERVAL 秒以内に controller を作り直す
/// - initializing: controller を作っている (前の controller を止めてから、アダプタを設定し終えるまで)
/// - connecting: Switch からの接続 (ペアリング・再接続) を待ち受けている。接続してきた Switch との初期化の間も含む
/// - reconnecting: こちらから Switch へ接続している。接続した後、Switch が handshake で player 番号を決めるまでを含む
/// - connected: 再接続の対象の Switch に接続し、Switch が player 番号を決めた。入力を受け付ける
/// - crashed: controller が失敗で止まった (理由は error)。mode が pairing か、再接続の対象があれば、RETRY_INTERVAL 秒以内に作り直す
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum ConnectionState {
    Disconnected,
    Initializing,
    Connecting,
    Reconnecting,
    Connected,
    Crashed,
}

impl ConnectionState {
    pub(crate) const ALL: [Self; 6] = [
        Self::Disconnected,
        Self::Initializing,
        Self::Connecting,
        Self::Reconnecting,
        Self::Connected,
        Self::Crashed,
    ];

    /// API の応答に書く名前。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Disconnected => "disconnected",
            Self::Initializing => "initializing",
            Self::Connecting => "connecting",
            Self::Reconnecting => "reconnecting",
            Self::Connected => "connected",
            Self::Crashed => "crashed",
        }
    }
}

/// API が保とうとする接続。
///
/// - reconnect: 再接続の対象があれば、その Switch との接続を保つ (切れたら、待ち受けるか、こちらから再接続する)。
///   待ち受けに対象と別の Switch が接続したら、入力を送らずに切る。対象が無ければ何もしない
/// - pairing: ペアリングを待ち受ける (/api/pair の後)。最初に接続した Switch を再接続の対象にして reconnect に戻る
/// - stopped: 接続しない (/api/disconnect の後)。/api/reconnect か /api/pair を送るまで続く
///
/// reconnect と stopped は、API が起動し直しても続く。pairing の途中で起動し直すと、ペアリングを始める前の対象を残して
/// stopped になる。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum ConnectionMode {
    Reconnect,
    Pairing,
    Stopped,
}

impl ConnectionMode {
    pub(crate) const ALL: [Self; 3] = [Self::Reconnect, Self::Pairing, Self::Stopped];

    /// API の応答に書く名前。
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Reconnect => "reconnect",
            Self::Pairing => "pairing",
            Self::Stopped => "stopped",
        }
    }
}

/// こちらから Switch へ再接続した 1 回の試行の結果。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum ReconnectResult {
    /// Switch が player 番号を決めた (state が connected になった)
    Connected,
    /// Switch が接続を受けた後、player 番号を決める前に失敗した
    Dropped,
    /// Switch が接続を受ける前に失敗した
    NotAccepted,
    /// 結果が出ないまま [`RECONNECTING_TIMEOUT`] を過ぎたので、見張りが止めた
    TimedOut,
    /// controller が失敗で止まった (state が crashed になった)
    Crashed,
    /// 結果が出る前に、接続を変える操作かアダプタのリセットで止めた
    Stopped,
}

impl ReconnectResult {
    pub(crate) const ALL: [Self; 6] = [
        Self::Connected,
        Self::Dropped,
        Self::NotAccepted,
        Self::TimedOut,
        Self::Crashed,
        Self::Stopped,
    ];

    /// メトリクスの label と journal に書く名前。
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Connected => "connected",
            Self::Dropped => "dropped",
            Self::NotAccepted => "not_accepted",
            Self::TimedOut => "timed_out",
            Self::Crashed => "crashed",
            Self::Stopped => "stopped",
        }
    }
}

/// [`Controller`] を作ってから数えた回数。
#[derive(Clone, Debug, Default)]
pub(crate) struct ConnectionCounts {
    /// こちらからの再接続の試行の、結果ごとの数。1 回も無い結果は含まない
    pub(crate) reconnect_attempts: HashMap<ReconnectResult, u64>,
    /// アダプタを USB でリセットしようとした数 (リセットに失敗したものを含む)
    pub(crate) adapter_resets: u64,
    /// controller が失敗で止まった (state が crashed になった) 数
    pub(crate) crashes: u64,
    /// 見張りがアダプタを使えなかった数 (/api/reconnect 等の操作で使えなかったものは含まない)
    pub(crate) adapter_unavailable: u64,
}

#[derive(Clone, Debug, Serialize, ToSchema)]
#[schema(as = StatusResponse)]
pub struct Status {
    pub state: ConnectionState,
    pub mode: ConnectionMode,
    /// 再接続の対象の Switch (英字は大文字)。/api/pair の後に最初に接続した Switch か、/api/reconnect で渡した address に替わる
    #[schema(value_type = Option<String>, required = true)]
    pub switch_address: Option<Address>,
    /// 直近の接続の失敗の理由。Switch に接続すると null に戻る
    #[schema(required = true)]
    pub error: Option<String>,
    /// Switch が割り当てた player 番号 (1〜4)。接続していなければ null
    #[schema(required = true)]
    pub player: Option<u8>,
    /// 実行中と実行を待つ入力が終わるまでの見込みの秒数。接続していなければ 0。60 を超えている間、入力は 429 で断られる
    pub pending_input_seconds: f64,
    /// 入力を送ってよい状態の識別子。接続が替わったとき (同じ Switch への再接続と API の起動し直しを含む) と、/api/clear で
    /// 入力を止めたときに変わる。入力に付けて送ると、その後に変わっていれば送らずに 409 を返す。接続していなければ null
    #[schema(required = true)]
    pub input_epoch: Option<String>,
    /// BlueZ から読んだ状態 (switch_bonded は、この API が残した link key も含む)。bluetoothd に問い合わせられないときは null
    #[schema(required = true)]
    pub bluetooth: Option<BluetoothStatus>,
}

/// Controller を作れない。
#[derive(Debug, thiserror::Error)]
pub enum StartError {
    #[error(transparent)]
    UnreadableTarget(#[from] UnreadableTargetError),
    #[error("cannot register the pairing agent with BlueZ: {0}")]
    Agent(AdapterUnavailableError),
    #[error("cannot receive Bluetooth link keys: {0}")]
    LinkKeyEvents(std::io::Error),
}

struct PendingInput {
    id: String,
    cycles: u64,
    sent_at: Duration,
}

/// アダプタをリセットするまでの時間を計る。
struct AdapterResetTimer {
    /// 計り始めた時刻か、最後にアダプタのリセットを試した (リセットできないと確かめた場合を含む) 時刻。計っていなければ None
    since: Option<Duration>,
    delay: Duration,
}

impl AdapterResetTimer {
    fn stopped(delay: Duration) -> Self {
        Self { since: None, delay }
    }

    fn expired(&self, now: Duration) -> bool {
        self.since.is_some_and(|since| now.saturating_sub(since) >= self.delay)
    }

    /// 計っていれば、リセットを試した `now` から計り直す。時間が来ていれば、リセットしてもつながらないことが続いているので、
    /// 次は倍の時間 ([`MAX_ADAPTER_RESET_DELAY`] まで) を待つ。
    fn restart_after_reset(&mut self, now: Duration) {
        if self.expired(now) {
            self.delay = self.delay.saturating_mul(2).min(MAX_ADAPTER_RESET_DELAY);
        }
        self.since = self.since.map(|_| now);
    }
}

/// 今の controller の番号と、1 回で読んだその session の状態。
#[derive(PartialEq, Eq)]
struct Snapshot {
    index: u64,
    state: SessionState,
}

/// Switch 2 に 1 台の Pro Controller として接続し、接続が切れたら再接続を待つ。
///
/// 再接続の対象は、ペアリングで接続した Switch か、[`Controller::reconnect`] で渡した address。
/// ペアリングで決まった link key を kernel から受け取って残す (Switch 2 はペアリングで No Bonding を指定するので、kernel は
/// 接続が切れると key を消し、BlueZ も保存しない)。対象の key をこの API か BlueZ が持つときは、こちらから再接続を試し続ける
/// (失敗した直後は短い間隔で試し直し、Switch が接続を受けずに失敗した試行が続くと retry_interval まで間隔を延ばす)。key が
/// 無いときは、こちらから接続しても認証できないので、待ち受けを続けて本体からの再接続・再ペアリングを待つ。
pub struct Controller {
    bluetooth: Arc<dyn Bluetooth>,
    clock: Arc<dyn Clock>,
    notifier: Notifier,
    /// 接続を変える操作 (ペアリング・再接続・切断・watcher の作り直し・終了) を 1 つずつ行う。Bluetooth の呼び出しと待ちは
    /// この lock だけを持って行い、`state` の lock は値を読み書きする間だけ持つので、状態の読み出しと入力はそれを待たない
    operation: Mutex<()>,
    state: Mutex<State>,
    /// 再接続の対象と mode と link key を残す file。書くのは接続を変える操作 (`operation` の lock を持つ) だけで、書く間に
    /// `state` の lock を持たない
    target_file: Mutex<Option<SavedTargetFile>>,
    /// kernel の link key の一覧 (Load Link Keys は一覧を置き換える) への書き込みを 1 つずつにする。並べると、前の対象の
    /// key で今の対象の key を置き換えうる
    kernel_link_keys: Mutex<()>,
    stopped: Mutex<bool>,
    stop_requested: Condvar,
    link_keys_closing: AtomicBool,
    link_key_events: Mutex<Option<Box<dyn LinkKeyEvents>>>,
    /// 接続を見張る thread と、link key を受け取る thread
    threads: Mutex<Option<(JoinHandle<()>, JoinHandle<()>)>>,
}

struct State {
    session: Option<(u64, Box<dyn Session>)>,
    /// 結果をまだ数えていない、こちらからの再接続の試行の相手
    uncounted_reconnect: Option<Address>,
    /// 最後に失敗を数えた controller の番号
    counted_crash: Option<u64>,
    counts: ConnectionCounts,
    /// controller を作り直している (前の controller を止めてから、次の controller を作り終えるまで)
    attaching: bool,
    next_index: u64,
    /// 最後に controller を作ったアダプタ。link key はこのアダプタのものだけを受け取る
    adapter: Option<Adapter>,
    switch_address: Option<Address>,
    /// Switch ごとの、ペアリングで決まった link key。file には再接続の対象の key だけを残す
    link_keys: HashMap<Address, PairedKey>,
    mode: ConnectionMode,
    retry_interval: Duration,
    /// 次に作り直す時刻 ([`Clock::now`])
    next_retry: Duration,
    /// 最後に attach を終えた時刻。接続が切れた後に見張りが作り直すのは、この時刻から [`MIN_RETRY_INTERVAL`] たってから
    attached_at: Duration,
    /// こちらからの次の再接続の試行が失敗したときに、その次の試行までに待つ秒数。試行の成否は時間帯で大きく変わり、続けて
    /// 試すと通ることがあるので、失敗の直後は作り直す間隔の下限から試し直し、続けて失敗するたびに倍にして retry_interval まで
    /// 延ばす。Switch が接続を受けた後に失敗した試行 ([`SessionState::reconnect_accepted`]) では延ばさない
    reconnect_retry_interval: Duration,
    /// mode が reconnect で、再接続の対象とつながっていない間の timer ([`ADAPTER_RESET_DELAY`])
    unreachable_timer: AdapterResetTimer,
    /// こちらからの再接続が [`ReconnectResult::Dropped`] で終わり続けている間の timer ([`DROPPED_ADAPTER_RESET_DELAY`])。
    /// [`ReconnectResult::NotAccepted`] が 2 回続くと止めるが、延びた時間は残す。戻すと、2 つの結果が混ざる間、短い間隔で
    /// リセットし続ける
    dropped_timer: AdapterResetTimer,
    /// こちらからの再接続が、最後に [`ReconnectResult::Dropped`] で終わった後に、[`ReconnectResult::NotAccepted`] で終わったか。
    /// 間に挟まるほかの結果は、Switch が起きている根拠にならないので、false に戻さない
    not_accepted_since_dropped: bool,
    /// リセットした後、BlueZ に現れ直したかをまだ確かめていないアダプタ。controller を作ると None に戻る
    returning_adapter: Option<Adapter>,
    error: Option<String>,
    /// 送った順の、完了を確かめていない入力と、それを送った controller の番号。controller は Switch との 1 回の接続の間だけ
    /// 続き、作り直すと積んだ入力は捨てられる
    pending_inputs: VecDeque<PendingInput>,
    pending_controller: Option<u64>,
    /// input_epoch に含める値。controller の番号は API を起動し直すと 0 から数え直すので、起動ごとに変わる値も
    /// 含める。clear_input の回数は、止めた前に作った入力を見分けるため
    boot_id: String,
    input_clears: u64,
    /// watcher が最後に見た controller の番号と状態、その状態を見始めた時刻
    observed: (Option<u64>, ConnectionState),
    observed_since: Duration,
    /// watcher が見ている待ち受け (controller の番号と、その controller が待ち受けで handshake を始めた回数) と、それを
    /// 見始めた時刻。待ち受けていない間は None
    listener: Option<((u64, u32), Duration)>,
}

impl Controller {
    /// `state_directory` を渡すと、再接続の対象と mode と、対象の link key をそこに残し、次に作ったときに使う。
    /// `switch_address` は、残した対象が無いとき (最初の起動等) の対象にする。`retry_interval` は controller を作り直す間隔
    /// ([`crate::settings::Settings::retry_interval`])。見張りの周期ごとに `notifier` で systemd の
    /// watchdog に知らせる。
    ///
    /// # Errors
    ///
    /// `state_directory` に残した file を読めない、ペアリングを承認する agent を BlueZ に登録できない、または link key を
    /// 受け取れない (CAP_NET_ADMIN が無い等)。
    pub fn new(
        bluetooth: Arc<dyn Bluetooth>,
        clock: Arc<dyn Clock>,
        notifier: Notifier,
        switch_address: Option<Address>,
        retry_interval: Duration,
        state_directory: Option<&std::path::Path>,
    ) -> Result<Arc<Self>, StartError> {
        let mut target_file = state_directory.map(SavedTargetFile::new);
        let saved = match &mut target_file {
            Some(file) => file.load()?,
            None => None,
        };
        // ペアリングを承認できるようになってから、起動を終えたことにする
        bluetooth.register_agent().map_err(StartError::Agent)?;
        let link_key_events = bluetooth.link_key_events().map_err(StartError::LinkKeyEvents)?;
        let saved_address = saved.as_ref().and_then(|saved| saved.switch_address);
        // SWITCH_ADDRESS を書き換えて起動し直しても対象は替わらないので、使わなかったことを journal に残す
        if let (Some(saved_address), Some(switch_address)) = (saved_address, switch_address)
            && saved_address != switch_address
        {
            warn!(
                "SWITCH_ADDRESS {switch_address} is not used: the saved reconnect target {saved_address} takes \
                 precedence (change it with /api/reconnect or /api/pair)"
            );
        }
        let mut link_keys = HashMap::new();
        if let Some(SavedTarget {
            switch_address: Some(address),
            link_key: Some(key),
            ..
        }) = &saved
        {
            link_keys.insert(*address, key.clone());
        }
        let mode = match saved.as_ref().map(|saved| saved.mode) {
            None | Some(SavedMode::Reconnect) => ConnectionMode::Reconnect,
            Some(SavedMode::Stopped) => ConnectionMode::Stopped,
        };
        let now = clock.now();
        let state = State {
            session: None,
            uncounted_reconnect: None,
            counted_crash: None,
            counts: ConnectionCounts::default(),
            attaching: false,
            next_index: 0,
            adapter: None,
            // file が無いときに加えて、対象の無い file (SWITCH_ADDRESS を設定せずに起動した後に残る) のときも
            // SWITCH_ADDRESS を使う
            switch_address: saved_address.or(switch_address),
            link_keys,
            mode,
            retry_interval,
            next_retry: Duration::ZERO,
            attached_at: Duration::ZERO,
            reconnect_retry_interval: MIN_RETRY_INTERVAL,
            unreachable_timer: AdapterResetTimer::stopped(ADAPTER_RESET_DELAY),
            dropped_timer: AdapterResetTimer::stopped(DROPPED_ADAPTER_RESET_DELAY),
            not_accepted_since_dropped: false,
            returning_adapter: None,
            error: None,
            pending_inputs: VecDeque::new(),
            pending_controller: None,
            boot_id: format!("{:032x}", rand::rng().random::<u128>()),
            input_clears: 0,
            observed: (None, ConnectionState::Disconnected),
            observed_since: now,
            listener: None,
        };
        Ok(Arc::new(Self {
            bluetooth,
            clock,
            notifier,
            operation: Mutex::new(()),
            state: Mutex::new(state),
            target_file: Mutex::new(target_file),
            kernel_link_keys: Mutex::new(()),
            stopped: Mutex::new(false),
            stop_requested: Condvar::new(),
            link_keys_closing: AtomicBool::new(false),
            link_key_events: Mutex::new(Some(link_key_events)),
            threads: Mutex::new(None),
        }))
    }

    /// 接続を見張る thread と、link key を受け取る thread を始める。
    ///
    /// # Panics
    ///
    /// 既に始めている。
    pub fn start(self: &Arc<Self>) {
        let mut events = lock(&self.link_key_events)
            .take()
            .expect("the controller is started once");
        let watcher = Arc::clone(self);
        let receiver = Arc::clone(self);
        let watcher = thread::Builder::new()
            .name("watcher".to_owned())
            .spawn(move || watcher.watch())
            .expect("cannot start the watcher thread");
        let receiver = thread::Builder::new()
            .name("link-keys".to_owned())
            .spawn(move || receiver.receive_link_keys(events.as_mut()))
            .expect("cannot start the link key thread");
        *lock(&self.threads) = Some((watcher, receiver));
    }

    /// 見張りと link key の受け取りを止め、今の対象を残して controller を外す。
    ///
    /// # Panics
    ///
    /// 見張りか link key の受け取りの thread が panic した (見張りは panic を捕まえて process を終える)。
    pub fn close(&self) {
        *lock(&self.stopped) = true;
        self.stop_requested.notify_all();
        let threads = lock(&self.threads).take();
        let (watcher, receiver) = threads.unzip();
        if let Some(watcher) = watcher {
            // close から戻った後に watcher が systemd へ通知しないよう、周期の途中なら終えるまで待つ
            watcher.join().expect("the watcher does not panic");
        }
        let _operation = lock(&self.operation);
        self.detach();
        // ペアリングで決まった key は接続を終えるより先に届くので、session を止めてから、届いた key を受け取り切って保存する
        if let Some(receiver) = receiver {
            self.link_keys_closing.store(true, Ordering::SeqCst);
            receiver.join().expect("the link key receiver does not panic");
        }
        self.save_target();
    }

    /// 今の接続を切ってペアリングを待ち受け、最初に接続した Switch を再接続の対象にする。接続するまでは今の対象を残す。
    /// 待ち受けを作れなかったときや待ち受けが落ちたときは、RETRY_INTERVAL ごとに作り直す。
    ///
    /// # Errors
    ///
    /// Bluetooth のアダプタを使えない。
    pub fn pair(&self) -> Result<(), RequestError> {
        let _operation = lock(&self.operation);
        lock(&self.state).attaching = true;
        // 前の controller に接続していた Switch を、このペアリングで接続した Switch と見なさないよう、外してから mode を変える
        self.detach();
        lock(&self.state).stop_reconnecting(ConnectionMode::Pairing);
        self.save_target();
        self.attach(SessionTarget::AnySwitch)?;
        Ok(())
    }

    /// `switch_address` (省略すると今の再接続の対象) の Switch へ接続し直し、mode を reconnect に戻す。
    ///
    /// link key をこの API も BlueZ も持たない Switch には、こちらから接続せず、待ち受けを作り直す。
    ///
    /// # Errors
    ///
    /// address を省略し再接続の対象も無い、Switch に接続していて接続し直す相手の link key が無い (今の接続を切ると、本体から
    /// 接続してくるまで戻らない)、または Bluetooth のアダプタを使えない。
    pub fn reconnect(&self, switch_address: Option<Address>) -> Result<(), RequestError> {
        let _operation = lock(&self.operation);
        // address を省いたときの対象と、その link key の有無は、bluetoothd の応答と session の停止を待つ間にペアリングを終えると
        // 替わりうる (同じ Switch と再ペアリングすると key だけが替わる)。応答を待つ間に終えたら、終えた後の状態で決め直す
        // (ペアリングを終えると mode は reconnect になるので、決め直すのは 1 回まで)
        let (address, bonded) = loop {
            let (address, was_pairing) = {
                let mut state = lock(&self.state);
                state.refresh();
                (
                    switch_address.or(state.switch_address),
                    state.mode == ConnectionMode::Pairing,
                )
            };
            let Some(address) = address else {
                return Err(RequestError::NotConnected(
                    "no Switch to reconnect to: pair first or pass switch_address".to_owned(),
                ));
            };
            let paired_meanwhile =
                |state: &State| switch_address.is_none() && was_pairing && state.mode != ConnectionMode::Pairing;
            let bonded = self.has_link_key(address);
            let (bonded, previous) = {
                let mut state = lock(&self.state);
                // bluetoothd の応答を待つ間に接続を終えた Switch も切らないよう、待った後の状態で決める
                let (_, connection_state) = state.refresh();
                if paired_meanwhile(&state) {
                    continue;
                }
                let bonded = bonded?;
                if !bonded && connection_state == ConnectionState::Connected {
                    return Err(RequestError::AlreadyConnected(format!(
                        "connected to a Switch, and {address} has no stored link key: reconnecting would drop the \
                         connection until the Switch connects again; send /api/disconnect first"
                    )));
                }
                state.attaching = true;
                (bonded, state.session.take())
            };
            self.stop_session(previous, ReconnectResult::Stopped);
            let mut state = lock(&self.state);
            // 接続し直すよう頼まれたときは、それまでに失敗が続いていても、失敗の直後から早く試し直す
            state.reconnect_retry_interval = MIN_RETRY_INTERVAL;
            state.restart_extended_unreachable_timer();
            // 止めるまでにペアリングを終えた。その接続は止めたので、問い合わせ直して失敗で断ることはせず、ペアリングで決まった
            // 対象へ、見張りにすぐ接続させる
            if paired_meanwhile(&state) {
                state.attaching = false;
                state.next_retry = self.clock.now();
                drop(state);
                self.save_target();
                return Ok(());
            }
            if state.switch_address != Some(address) {
                // 前の対象とつながらなかった時間を、新しい対象に持ち越さない
                state.stop_adapter_reset_timers();
            }
            state.switch_address = Some(address);
            state.mode = ConnectionMode::Reconnect;
            break (address, bonded);
        };
        self.save_target();
        // link key が無い相手には、こちらから接続しても認証できないので待ち受ける
        self.attach(if bonded {
            SessionTarget::Reconnect(address)
        } else {
            SessionTarget::Listen(address)
        })?;
        Ok(())
    }

    /// 接続を切り、/api/reconnect か /api/pair を送るまで接続しない。再接続の対象は残す。
    pub fn disconnect(&self) {
        let _operation = lock(&self.operation);
        self.detach();
        lock(&self.state).stop_reconnecting(ConnectionMode::Stopped);
        self.save_target();
    }

    /// 実行中と待ち行列の入力を捨て、押している入力を離し、新しい input_epoch を返す。
    ///
    /// `input_epoch` を渡すと、今の input_epoch と同じときだけ捨てる。Switch に接続していなければ、何もせず None を返す。
    ///
    /// # Errors
    ///
    /// `input_epoch` が今の値と違う (接続していないときを含む)。
    pub fn clear_input(&self, input_epoch: Option<&str>) -> Result<Option<String>, RequestError> {
        let mut state = lock(&self.state);
        let (snapshot, connection_state) = state.refresh();
        let connected = snapshot.filter(|_| connection_state == ConnectionState::Connected);
        if let Some(input_epoch) = input_epoch
            && connected
                .as_ref()
                .is_none_or(|connected| input_epoch != state.input_epoch(connected))
        {
            return Err(RequestError::StaleInputEpoch);
        }
        // 積んだ入力は切断のときに捨てているので、接続していなければ捨てるものが無い
        let Some(connected) = connected else {
            return Ok(None);
        };
        let id = new_input_id();
        state.send(SessionCommand::Clear { id: id.clone() });
        // session は、捨てた入力の代わりに入力を離す macro を clear と同じ ID で積む
        state.pending_inputs.clear();
        state.pending_inputs.push_back(PendingInput {
            id,
            cycles: Macro::release().cycles(),
            sent_at: self.clock.now(),
        });
        state.pending_controller = Some(connected.index);
        state.input_clears += 1;
        Ok(Some(state.input_epoch(&connected)))
    }

    pub fn status(&self) -> Status {
        let (status, adapter_path, paired) = {
            let mut state = lock(&self.state);
            let (snapshot, connection_state) = state.refresh();
            let adapter_path = snapshot
                .as_ref()
                .and(state.adapter.as_ref())
                .map(|adapter| adapter.path.clone());
            let connected = snapshot.filter(|_| connection_state == ConnectionState::Connected);
            // player 番号は接続している間にしか書かないので、切断の後も前の接続の番号が残る
            let player = connected.as_ref().and_then(|connected| connected.state.player);
            // 切断と controller の作り直しで、session は積んだ入力を捨てる
            let pending_input_cycles = match &connected {
                Some(connected) => state.settle_pending_inputs(connected, self.clock.now()),
                None => 0,
            };
            let input_epoch = connected.as_ref().map(|connected| state.input_epoch(connected));
            let paired = state
                .switch_address
                .and_then(|address| state.link_keys.get(&address).cloned());
            let status = Status {
                state: connection_state,
                mode: state.mode,
                switch_address: state.switch_address,
                error: state.error.clone(),
                player,
                #[expect(clippy::cast_precision_loss, reason = "周期の数は f64 で正確に表せる範囲に収まる")]
                pending_input_seconds: pending_input_cycles as f64 / f64::from(CYCLES_PER_SECOND),
                input_epoch,
                bluetooth: None,
            };
            (status, adapter_path, paired)
        };
        // bluetoothd が応答しないと問い合わせは数秒待つので、その間 watcher と入力を止めないよう lock の外で読む
        let mut bluetooth =
            bluez::bluetooth_status(self.bluetooth.as_ref(), adapter_path.as_deref(), status.switch_address);
        // BlueZ は Switch 2 の link key を保存しないので、この API が使うアダプタで残した key も含めて答える
        if let (Some(bluetooth), Some(paired)) = (&mut bluetooth, paired) {
            let adapter_address = match bluetooth.adapter_address {
                Some(address) => Some(address),
                None => bluez::find_adapter(self.bluetooth.as_ref())
                    .ok()
                    .map(|adapter| adapter.address),
            };
            if adapter_address == Some(paired.adapter_address) {
                bluetooth.switch_bonded = Some(true);
            }
        }
        Status { bluetooth, ..status }
    }

    /// 接続の状態と mode と、数えた回数。[`Controller::status`] と違い bluetoothd に問い合わせないので、bluetoothd が
    /// 応答しないときも待たない。
    pub(crate) fn metrics(&self) -> (ConnectionState, ConnectionMode, ConnectionCounts) {
        let mut state = lock(&self.state);
        let (_, connection_state) = state.refresh();
        (connection_state, state.mode, state.counts.clone())
    }

    /// `input` を入力の列に積み、完了を待たずに入力の ID を返す。
    ///
    /// `input_epoch` を渡すと、今の input_epoch と同じときだけ積む。
    ///
    /// # Errors
    ///
    /// 再接続の対象の Switch に接続していない、`input_epoch` が今の値と違う、または実行を待つ入力が多すぎる。
    pub fn send_input(&self, input: Macro, input_epoch: Option<&str>) -> Result<String, RequestError> {
        let mut state = lock(&self.state);
        let (snapshot, connection_state) = state.refresh();
        let Some(snapshot) = snapshot.filter(|_| connection_state == ConnectionState::Connected) else {
            return Err(RequestError::NotConnected(format!(
                "controller is {}",
                connection_state.as_str()
            )));
        };
        if input_epoch.is_some_and(|input_epoch| input_epoch != state.input_epoch(&snapshot)) {
            return Err(RequestError::StaleInputEpoch);
        }
        let now = self.clock.now();
        let pending_cycles = state.settle_pending_inputs(&snapshot, now);
        if pending_cycles > MAX_PENDING_INPUT_CYCLES {
            return Err(RequestError::InputBacklog {
                message: format!(
                    "{:.0}s of input is waiting; wait or send /api/clear",
                    input_duration(pending_cycles).as_secs_f64()
                ),
                retry_after: input_duration(pending_cycles - MAX_PENDING_INPUT_CYCLES),
            });
        }
        let id = new_input_id();
        let cycles = input.cycles();
        state.send(SessionCommand::Input { id: id.clone(), input });
        state.pending_inputs.push_back(PendingInput {
            id: id.clone(),
            cycles,
            sent_at: now,
        });
        Ok(id)
    }

    /// こちらから `address` の Switch へ接続したときに認証できる link key があるか。API が使うアダプタでペアリングして
    /// この API が残した key か、BlueZ が保存した key。
    fn has_link_key(&self, address: Address) -> Result<bool, AdapterUnavailableError> {
        let paired = lock(&self.state).link_keys.get(&address).cloned();
        // アダプタを問い合わせるのは、この API が key を持つときだけ。持たない Switch では、アダプタが無くても判断できる
        if let Some(paired) = paired
            && paired.adapter_address == bluez::find_adapter(self.bluetooth.as_ref())?.address
        {
            return Ok(true);
        }
        bluez::is_bonded(self.bluetooth.as_ref(), address)
    }

    /// `target` に接続する controller を作る。前の controller を外し、`attaching` を立ててから呼ぶ。
    fn attach(&self, target: SessionTarget) -> Result<(), AdapterUnavailableError> {
        let result = self.create_session(target);
        let mut state = lock(&self.state);
        state.attaching = false;
        // 待ち受けと、作り終えられなかったとき (アダプタを使えない等) は、RETRY_INTERVAL の後に作り直す
        let mut retry_interval = state.retry_interval;
        match &result {
            Ok(()) if matches!(target, SessionTarget::Reconnect(_)) => {
                retry_interval = state.reconnect_retry_interval;
                state.reconnect_retry_interval = retry_interval.saturating_mul(2).min(state.retry_interval);
            }
            Ok(()) => {}
            Err(error) => state.error = Some(error.to_string()),
        }
        // 次に作り直すのは、作り終えてから retry_interval の後。作成に長くかかっても (bluetoothd が応答しない等)、作り直しの
        // 間に要求が lock を取れる時間を残す
        state.attached_at = self.clock.now();
        state.next_retry = state.attached_at.saturating_add(retry_interval);
        result
    }

    /// controller を外し、止まるまで待つ (止まるのは state の lock を離してから待つ)。
    fn detach(&self) {
        let session = lock(&self.state).session.take();
        self.stop_session(session, ReconnectResult::Stopped);
    }

    /// state から外した `session` を止め、止まるまで待つ。止まるまでにペアリングを終えた Switch も再接続の対象に写す。
    /// こちらからの再接続の試行に、止まるまでに結果が出なければ、`unfinished_reconnect` を結果として数える。
    fn stop_session(&self, session: Option<(u64, Box<dyn Session>)>, unfinished_reconnect: ReconnectResult) {
        if let Some((index, session)) = session {
            let stopped = session.stop();
            let mut state = lock(&self.state);
            state.record(&Snapshot { index, state: stopped });
            state.count_reconnect(unfinished_reconnect);
        }
    }

    /// 再接続の対象と mode と、対象の link key を file に残す。接続を変える操作 (`operation` の lock を持つ) から呼ぶ。
    /// 呼び出しを 1 つずつにしないと、先に読んだ古い内容を後から書きうる。
    fn save_target(&self) {
        let target = lock(&self.state).saved_target();
        if let Some(file) = lock(&self.target_file).as_mut() {
            file.save(&target);
        }
    }

    fn create_session(&self, target: SessionTarget) -> Result<(), AdapterUnavailableError> {
        let adapter = bluez::find_adapter(self.bluetooth.as_ref())?;
        let switch_address = {
            let mut state = lock(&self.state);
            state.adapter = Some(adapter.clone());
            state.returning_adapter = None;
            state.switch_address
        };
        if let Some(address) = switch_address {
            // 前の接続 (ACL) が残っていると、Switch は張り直した HID の接続で handshake をせず、入力を受け付けない
            self.bluetooth.disconnect(adapter.index(), address)?;
            if matches!(target, SessionTarget::Reconnect(_)) {
                self.clock.sleep(DELAY_AFTER_DISCONNECT);
            }
            // Switch は、こちらからの接続にも待ち受けへの接続にも、覚えている key で認証を求める。kernel はペアリングした
            // 接続が切れると key を消し、bluetoothd は起動すると kernel の key の一覧を置き換えるので、残した key を戻す。
            // 前の接続を切る前に戻すと、その接続の後始末で kernel が消す
            let _kernel_link_keys = lock(&self.kernel_link_keys);
            let key = lock(&self.state).link_key_for(address, adapter.address);
            if let Some(key) = key {
                self.bluetooth.load_link_key(adapter.index(), address, &key)?;
            }
        }
        let session = match self.bluetooth.start_session(&adapter, target) {
            Ok(session) => session,
            Err(error) => fatal(&format!("cannot start a controller session: {error}")),
        };
        {
            let mut state = lock(&self.state);
            let index = state.next_index;
            state.session = Some((index, session));
            state.uncounted_reconnect = match target {
                SessionTarget::Reconnect(address) => Some(address),
                SessionTarget::Listen(_) | SessionTarget::AnySwitch => None,
            };
            state.next_index += 1;
        }
        // 作り始め (initializing) を抜けるまで待つ。こちらから接続する session は handshake を待たずに connected へ移り
        // うるので、initializing を抜けたら戻る
        while lock(&self.state)
            .session
            .as_ref()
            .is_some_and(|(_, session)| session.state().phase == SessionPhase::Initializing)
        {
            thread::sleep(SESSION_START_POLL);
        }
        Ok(())
    }

    fn receive_link_keys(&self, events: &mut dyn LinkKeyEvents) {
        loop {
            match events.next(&self.link_keys_closing) {
                Ok(Some(event)) => self.apply_link_key_event(&event),
                Ok(None) => return,
                // 受け取れないまま動き続けると、次にペアリングした Switch へ再接続できなくなる
                Err(error) => fatal(&format!("cannot receive link keys: {error}")),
            }
        }
    }

    fn apply_link_key_event(&self, event: &LinkKeyEvent) {
        // 戻すときは、戻す key と相手を、kernel の key の一覧への書き込みと 1 つずつに決める
        let _kernel_link_keys = event.key.is_none().then(|| lock(&self.kernel_link_keys));
        let (adapter, key) = {
            let mut state = lock(&self.state);
            // ほかのアダプタの key は、そのアダプタでしか使えない
            let Some(adapter) = state
                .adapter
                .clone()
                .filter(|adapter| adapter.index() == event.adapter_index)
            else {
                return;
            };
            if let Some(key) = &event.key {
                // ペアリングでは、接続した Switch を再接続の対象にするより先に key が届くので、相手によらず受け取る
                info!("received the link key for {}", event.address);
                state.link_keys.insert(
                    event.address,
                    PairedKey {
                        adapter_address: adapter.address,
                        key: key.clone(),
                    },
                );
                return;
            }
            // bluetoothd は一時のペアリングの接続が切れると、kernel の key を消す (Unpair Device)。その前に API が key を
            // 戻していたら消されるので、戻し直す。kernel は key を持っていたときだけ知らせる
            let Some(key) = state.link_key_for(event.address, adapter.address) else {
                return;
            };
            if state.switch_address != Some(event.address) {
                return;
            }
            (adapter, key)
        };
        if let Err(error) = self.bluetooth.load_link_key(adapter.index(), event.address, &key) {
            warn!("cannot restore the link key for {} again: {error}", event.address);
        }
    }

    fn watch(&self) {
        loop {
            {
                let stopped = lock(&self.stopped);
                let (stopped, _) = self
                    .stop_requested
                    .wait_timeout_while(stopped, Duration::from_secs(1), |stopped| !*stopped)
                    .unwrap_or_else(PoisonError::into_inner);
                if *stopped {
                    return;
                }
            }
            let result = catch_unwind(AssertUnwindSafe(|| {
                let _operation = lock(&self.operation);
                // 周期の待ちを終えた直後に close が始まったときは、外される controller を作り直さずに終える
                if *lock(&self.stopped) {
                    return Ok(false);
                }
                self.tick().map(|()| true)
            }));
            match result {
                Ok(Ok(true)) => {}
                Ok(Ok(false)) => return,
                // 次に試すのは RETRY_INTERVAL の後
                Ok(Err(error)) => {
                    warn!("cannot connect to the Switch: {error}");
                    lock(&self.state).counts.adapter_unavailable += 1;
                }
                // 想定外の失敗の後は状態が壊れていて、自動の再接続を続けられない。非 0 で終了し、systemd に API ごと
                // 起動し直させる (unit の Restart=on-failure)
                Err(_) => fatal("the controller watcher failed"),
            }
            // watcher が回っていることを systemd に伝える。lock の待ちや Bluetooth の呼び出しで止まると届かなくなり、unit の
            // WatchdogSec を過ぎると systemd が API を起動し直す。送れなかった 1 回は次の周期で送り直し、送れないまま
            // WatchdogSec を過ぎたときも systemd が起動し直す
            if let Err(error) = self.notifier.notify("WATCHDOG=1") {
                error!("cannot notify systemd: {error}");
            }
        }
    }

    fn tick(&self) -> Result<(), AdapterUnavailableError> {
        let now = self.clock.now();
        let (snapshot, connection_state) = {
            let mut state = lock(&self.state);
            let (snapshot, connection_state) = state.refresh();
            let index = state.session.as_ref().map(|(index, _)| *index);
            // 作り直した controller は、前の controller と同じ状態でも、作り直した後から時間を数える
            let changed = (index, connection_state) != state.observed;
            if changed {
                // 次の試行の時刻は controller を作ったときに決めるので、接続した後に切れたときは、その時刻を待たずに作り直す
                // (作り直す間隔の下限は守る)。connected の間に状態を読まなかった (見張りの 1 周期より短い接続) ときも、
                // 接続したときと同じく数え直す
                if connection_state == ConnectionState::Disconnected && snapshot.is_some() {
                    state.next_retry = state.attached_at.saturating_add(MIN_RETRY_INTERVAL);
                    state.reset_after_connecting();
                }
                // こちらからの試行が失敗して、待ち受けに移った
                if connection_state == ConnectionState::Connecting {
                    match snapshot.as_ref().and_then(|snapshot| reconnect_result(&snapshot.state)) {
                        // Switch が起きていて続けて試すと通りうるので、間隔を延ばさない。作ったときに延ばした間隔で予約した
                        // 次の試行も、作ってから下限の間隔に縮める。縮めるのは待ち受けに移ったのを見たときの 1 度だけで、後から
                        // 延ばした時刻 (問い合わせの失敗等) は残す
                        Some(ReconnectResult::Dropped) => {
                            state.reconnect_retry_interval = MIN_RETRY_INTERVAL;
                            state.next_retry = state
                                .next_retry
                                .min(state.attached_at.saturating_add(MIN_RETRY_INTERVAL));
                            if state.dropped_timer.since.is_none() {
                                state.dropped_timer.since = Some(now);
                                state.restart_extended_unreachable_timer();
                            }
                            state.not_accepted_since_dropped = false;
                        }
                        // 起きている Switch も、切る合間に接続を受けないことがある。2 回続けば、スリープに入ったかもしれない
                        Some(ReconnectResult::NotAccepted) => {
                            if state.not_accepted_since_dropped {
                                state.dropped_timer.since = None;
                            }
                            state.not_accepted_since_dropped = true;
                        }
                        _ => {}
                    }
                }
                state.observed = (index, connection_state);
                state.observed_since = now;
            }
            let listener = snapshot
                .as_ref()
                .filter(|snapshot| snapshot.state.phase == SessionPhase::Connecting)
                .map(|snapshot| (snapshot.index, snapshot.state.handshakes));
            if listener != state.listener.map(|(listener, _)| listener) {
                state.listener = listener.map(|listener| (listener, now));
            }
            if connection_state == ConnectionState::Crashed && changed {
                error!(
                    "controller {} stopped: {}",
                    index.unwrap_or_default(),
                    state.error.as_deref().unwrap_or_default()
                );
            }
            (snapshot, connection_state)
        };
        // file には今の対象と mode を写す (ペアリングで接続した Switch と、最初の起動で SWITCH_ADDRESS から決めた対象を含む)
        self.save_target();
        if connection_state == ConnectionState::Connected {
            return Ok(());
        }
        if self.reset_unresponsive_adapter(snapshot.as_ref(), now) {
            return Ok(());
        }
        self.retry_connection(snapshot.as_ref(), connection_state, now)
    }

    /// [`State::unreachable_timer`] か [`State::dropped_timer`] の時間が来ていれば、controller を外してアダプタをリセットする。
    /// リセットしたら true (作り直しは、アダプタが現れ直すのを待ってから次の周期以降に行う)。見張りが `snapshot` を見た後に
    /// session の状態が変わった (Switch が接続した等) ときと、待ち受けに接続した Switch と handshake をしている間は、
    /// 始まった接続を切らないよう、次の周期に延ばす。待ち受けを作った直後も ([`State::just_started_listening`]) 延ばす。
    /// リセットできないアダプタ (USB でない、device node に書き込めない) では、controller を外さずに、理由を error に残して
    /// 次のリセットの時刻まで待つ。
    fn reset_unresponsive_adapter(&self, snapshot: Option<&Snapshot>, now: Duration) -> bool {
        let adapter = {
            let mut state = lock(&self.state);
            if state.mode != ConnectionMode::Reconnect || state.switch_address.is_none() {
                return false;
            }
            state.unreachable_timer.since.get_or_insert(now);
            let expired = state.unreachable_timer.expired(now) || state.dropped_timer.expired(now);
            let Some(adapter) = state.adapter.clone() else {
                return false;
            };
            if !expired
                || snapshot.is_some_and(|snapshot| snapshot.state.phase == SessionPhase::Handshaking)
                || state.just_started_listening(now)
            {
                return false;
            }
            adapter
        };
        let reset_check = self.bluetooth.check_adapter_reset(&adapter);
        let previous = {
            let mut state = lock(&self.state);
            if state.refresh().0.as_ref() != snapshot {
                return false;
            }
            state.unreachable_timer.restart_after_reset(now);
            state.dropped_timer.restart_after_reset(now);
            let mut next_delay = state.unreachable_timer.delay;
            if state.dropped_timer.since.is_some() {
                next_delay = next_delay.min(state.dropped_timer.delay);
            }
            if let Err(error) = reset_check {
                warn!(
                    "the Switch has not connected; {error} (checking again in {} minutes)",
                    next_delay.as_secs() / 60
                );
                state.error = Some(error.to_string());
                return false;
            }
            warn!(
                "the Switch has not connected; resetting the Bluetooth adapter {} (the next reset waits {} minutes)",
                adapter.path,
                next_delay.as_secs() / 60,
            );
            // リセットで消えるアダプタの socket を、controller に持たせたままにしない。session の thread は lock の外で進むので、
            // 確かめた直後に Switch が接続し始めると、その接続も切る (次の周期から再接続を続ける)
            state.session.take()
        };
        self.stop_session(previous, ReconnectResult::Stopped);
        self.reset_adapter(&adapter);
        lock(&self.state).returning_adapter = Some(adapter);
        true
    }

    /// リセットしたアダプタが BlueZ に現れ直していなければ (driver が firmware を読み込み直せなかった等)、1 回だけリセットし
    /// 直す。リセットし直したら true。
    fn reset_missing_adapter(&self) -> bool {
        let Some(adapter) = lock(&self.state).returning_adapter.clone() else {
            return false;
        };
        // bluetoothd に問い合わせられなければ、次に作り直すときに確かめ直す
        let Ok(objects) = self.bluetooth.objects() else {
            return false;
        };
        lock(&self.state).returning_adapter = None;
        if objects
            .adapters
            .iter()
            .any(|visible| visible.address == adapter.address)
        {
            return false;
        }
        warn!(
            "the Bluetooth adapter has not come back after the reset; resetting {} again",
            adapter.path
        );
        self.reset_adapter(&adapter);
        true
    }

    /// controller を外したアダプタをリセットし、次に controller を作り直す時刻を決める。
    fn reset_adapter(&self, adapter: &Adapter) {
        let result = self.bluetooth.reset_adapter(adapter);
        let mut state = lock(&self.state);
        state.counts.adapter_resets += 1;
        if let Err(error) = result {
            warn!("{error}");
            state.error = Some(error.to_string());
        }
        // アダプタが現れ直す (数秒) のを待ってから作り直し、こちらからの再接続は短い間隔から試す。session の停止に時間が
        // かかりうるので、リセットを終えた時刻から数える
        state.next_retry = self.clock.now().saturating_add(MIN_RETRY_INTERVAL);
        state.reconnect_retry_interval = MIN_RETRY_INTERVAL;
    }

    fn retry_connection(
        &self,
        snapshot: Option<&Snapshot>,
        connection_state: ConnectionState,
        now: Duration,
    ) -> Result<(), AdapterUnavailableError> {
        let target = {
            let mut state = lock(&self.state);
            if state.mode == ConnectionMode::Stopped || now < state.next_retry {
                return Ok(());
            }
            // 待ち受けに接続した Switch と handshake をしている間は、作り直して切らない。終わらなければ session が期限で止まる
            if snapshot.is_some_and(|snapshot| snapshot.state.phase == SessionPhase::Handshaking) {
                return Ok(());
            }
            if state.mode == ConnectionMode::Pairing {
                None
            } else {
                // 次の試行の時刻を過ぎていても、待ち受けに移った直後は作り直さない。試行に時間がかかると、作ったときから数えた
                // その時刻を、待ち受けに移る前に過ぎている
                let just_started_listening = state.just_started_listening(now);
                let still_reconnecting = connection_state == ConnectionState::Reconnecting
                    && now.saturating_sub(state.observed_since) < RECONNECTING_TIMEOUT;
                let Some(target) = state.switch_address else {
                    return Ok(());
                };
                if just_started_listening || still_reconnecting {
                    return Ok(());
                }
                // bluetoothd に問い合わせられないときも、次に試すのは retry_interval の後にする
                state.next_retry = now.saturating_add(state.retry_interval);
                Some(target)
            }
        };
        if self.reset_missing_adapter() {
            return Ok(());
        }
        let Some(target) = target else {
            // ペアリングの待ち受け (connecting) は、作り直さずに続ける
            let next = (connection_state != ConnectionState::Connecting).then_some(SessionTarget::AnySwitch);
            return self.recreate(snapshot, next, now);
        };
        let next = if self.has_link_key(target)? {
            Some(SessionTarget::Reconnect(target))
        } else if connection_state != ConnectionState::Connecting {
            // link key が無い相手には、こちらから接続しても認証できないので、待ち受けを作って本体からの再接続を待つ。
            // 待ち受け (connecting) の間は、作り直すと本体からの接続を受けられない時間ができるので、そのまま続ける。
            Some(SessionTarget::Listen(target))
        } else {
            None
        };
        self.recreate(snapshot, next, now)
    }

    /// 見張りが `snapshot` を見て決めた `target` の controller に作り直す (None なら作り直さない)。決めた後に session の
    /// 状態が変わった (bluetoothd の応答を待つ間に Switch が接続した等) ときは、作り直さずに、次の周期で変わった後の状態から
    /// 決め直す。変わっていないことを確かめるのと同じ lock で session を外し、その間に始まった接続を切らないようにする。
    fn recreate(
        &self,
        snapshot: Option<&Snapshot>,
        target: Option<SessionTarget>,
        now: Duration,
    ) -> Result<(), AdapterUnavailableError> {
        let (previous, target) = {
            let mut state = lock(&self.state);
            if state.refresh().0.as_ref() != snapshot {
                state.next_retry = now;
                return Ok(());
            }
            let Some(target) = target else {
                return Ok(());
            };
            state.attaching = true;
            (state.session.take(), target)
        };
        // 見張りは、結果の出ていない再接続の試行を RECONNECTING_TIMEOUT まで待つ (retry_connection)
        self.stop_session(previous, ReconnectResult::TimedOut);
        // 前の試行の結果 (stop_session が書く) より先に書くと、journal でその結果がこの試行のものに見える
        match target {
            SessionTarget::AnySwitch => info!("waiting for a Switch to pair"),
            SessionTarget::Reconnect(address) => info!("reconnecting to {address}"),
            SessionTarget::Listen(address) => info!("waiting for {address} to reconnect"),
        }
        self.attach(target)
    }
}

impl State {
    /// 今の controller の session の状態の写しと接続の状態を返し、接続の結果を再接続の対象・mode・error と、数えた回数に写す。
    ///
    /// 状態・接続先・controller の番号は、別々に読むと間に切断と controller の作り直しが挟まりうるので、1 回で読んだ写しから
    /// 決める。state の lock を持つどの入口もこれで読むので、watcher の周期を待たずに、応答と入力の判断が同じ写しにそろう。
    fn refresh(&mut self) -> (Option<Snapshot>, ConnectionState) {
        let Some((index, session)) = &self.session else {
            let connection_state = if self.attaching {
                ConnectionState::Initializing
            } else {
                ConnectionState::Disconnected
            };
            return (None, connection_state);
        };
        let snapshot = Snapshot {
            index: *index,
            state: session.state(),
        };
        let connection_state = self.record(&snapshot);
        (Some(snapshot), connection_state)
    }

    /// controller の状態の写しから接続の状態を決め、接続の結果を再接続の対象・mode・error と、数えた回数に写す。
    fn record(&mut self, snapshot: &Snapshot) -> ConnectionState {
        // ペアリングの待ち受けは作るたびに新しい controller なので、最初の接続先が記録されていれば、この待ち受けに最初に
        // 接続した Switch。接続した直後に切断されても対象を覚えるよう、connected を見たときに限らない
        if self.mode == ConnectionMode::Pairing
            && let Some(paired) = snapshot.state.first_connection
        {
            info!("paired with {paired}; reconnecting to it from now on");
            self.switch_address = Some(paired);
            self.mode = ConnectionMode::Reconnect;
        }
        let connection_state = connection_state(&snapshot.state);
        // 失敗の理由は、作り直した後も接続するまで残す
        match (&snapshot.state.phase, connection_state) {
            (_, ConnectionState::Connected) => self.reset_after_connecting(),
            (SessionPhase::Crashed(error), _) => {
                self.error = Some(error.clone());
                if self.counted_crash.replace(snapshot.index) != Some(snapshot.index) {
                    self.counts.crashes += 1;
                }
            }
            _ => {}
        }
        if let Some(result) = reconnect_result(&snapshot.state) {
            self.count_reconnect(result);
        }
        connection_state
    }

    /// まだ数えていない再接続の試行があれば、`result` を結果として数える。
    fn count_reconnect(&mut self, result: ReconnectResult) {
        if let Some(address) = self.uncounted_reconnect.take() {
            info!("the attempt to reconnect to {address} ended: {}", result.as_str());
            *self.counts.reconnect_attempts.entry(result).or_default() += 1;
        }
    }

    /// Switch と接続したので、失敗の理由を消し、再接続の試行とアダプタのリセットの間隔を最初から数え直す。
    fn reset_after_connecting(&mut self) {
        self.error = None;
        self.reconnect_retry_interval = MIN_RETRY_INTERVAL;
        self.stop_adapter_reset_timers();
    }

    /// 再接続の対象との接続を保つのをやめ、`mode` に移る。
    fn stop_reconnecting(&mut self, mode: ConnectionMode) {
        self.mode = mode;
        self.stop_adapter_reset_timers();
    }

    /// アダプタをリセットするまでの時間を計るのをやめ、延びた時間も元へ戻す。
    fn stop_adapter_reset_timers(&mut self) {
        self.unreachable_timer = AdapterResetTimer::stopped(ADAPTER_RESET_DELAY);
        self.dropped_timer = AdapterResetTimer::stopped(DROPPED_ADAPTER_RESET_DELAY);
    }

    /// [`State::unreachable_timer`] がスリープの間に延びていれば、最初の時間から計り直す。延びていないときに計り直すと、短い
    /// 間隔で呼ばれ続ける間 (`/api/reconnect` を送り続ける client 等)、リセットが起きない。
    fn restart_extended_unreachable_timer(&mut self) {
        if self.unreachable_timer.delay > ADAPTER_RESET_DELAY {
            self.unreachable_timer = AdapterResetTimer::stopped(ADAPTER_RESET_DELAY);
        }
    }

    /// 見張りが待ち受けを見始めてから、作り直す間隔の下限がたっていない。待ち受けを作った直後 (試行に失敗して待ち受けに
    /// 移った、待ち受けに接続した Switch との handshake が切れた) は、本体からの接続を受けられるよう、作り直しもアダプタの
    /// リセットもしない。
    fn just_started_listening(&self, now: Duration) -> bool {
        self.listener
            .is_some_and(|(_, since)| now.saturating_sub(since) < MIN_RETRY_INTERVAL)
    }

    /// 接続している `snapshot` の input_epoch。接続が替わったとき (同じ Switch への再接続と API の起動し直しを含む) と、
    /// 入力を止めたときに変わる。
    fn input_epoch(&self, snapshot: &Snapshot) -> String {
        format!("{}-{}-{}", self.boot_id, snapshot.index, self.input_clears)
    }

    /// 完了した入力と前の接続に送った入力を外し、実行を待つ入力 (実行中の入力の残りを含む) の周期の数の見込みを返す。
    ///
    /// 見込みは、session が報告した完了で確かめる。経過した時間だけで減らすと、session が遅れた分 (CPU の不足、長い macro
    /// の展開) が見込みに入らず、実際に溜まる入力が上限を超えていく。
    fn settle_pending_inputs(&mut self, snapshot: &Snapshot, now: Duration) -> u64 {
        if self.pending_controller != Some(snapshot.index) {
            self.pending_inputs.clear();
            self.pending_controller = Some(snapshot.index);
        }
        let mut finished_at = Duration::ZERO;
        if let Some((finished_id, at)) = &snapshot.state.finished_input {
            finished_at = *at;
            if let Some(position) = self.pending_inputs.iter().position(|entry| entry.id == *finished_id) {
                self.pending_inputs.drain(..=position);
            }
        }
        let Some(head) = self.pending_inputs.front() else {
            return 0;
        };
        // 先頭の入力は、送った時刻と、その前の入力が完了した時刻の遅い方に始まる。経過した分を見込みから引くが、完了の
        // 報告が無い間は、先頭の入力の見込みより多くは引かない
        let started_at = head.sent_at.max(finished_at);
        let elapsed_cycles = now.saturating_sub(started_at).as_nanos() * u128::from(CYCLES_PER_SECOND) / 1_000_000_000;
        let elapsed = u64::try_from(elapsed_cycles).unwrap_or(u64::MAX).min(head.cycles);
        self.pending_inputs.iter().map(|entry| entry.cycles).sum::<u64>() - elapsed
    }

    fn send(&self, command: SessionCommand) {
        let (_, session) = self.session.as_ref().expect("a connected controller has a session");
        session.send(command);
    }

    /// `address` の Switch との、`adapter_address` のアダプタでのペアリングで残した link key。
    fn link_key_for(&self, address: Address, adapter_address: Address) -> Option<LinkKey> {
        self.link_keys
            .get(&address)
            .filter(|paired| paired.adapter_address == adapter_address)
            .map(|paired| paired.key.clone())
    }

    /// file に残す内容。pairing は stopped として残す。起動し直した後まで、接続した Switch を対象にする待ち受けを開かず、
    /// ペアリングを始める前の対象への入力も始めない。
    fn saved_target(&self) -> SavedTarget {
        let mode = match self.mode {
            ConnectionMode::Reconnect => SavedMode::Reconnect,
            ConnectionMode::Pairing | ConnectionMode::Stopped => SavedMode::Stopped,
        };
        SavedTarget {
            switch_address: self.switch_address,
            mode,
            link_key: self
                .switch_address
                .and_then(|address| self.link_keys.get(&address).cloned()),
        }
    }
}

/// session の状態の写しから決めた接続の状態。
fn connection_state(session: &SessionState) -> ConnectionState {
    match session.phase {
        SessionPhase::Initializing => ConnectionState::Initializing,
        SessionPhase::Connecting | SessionPhase::Handshaking => ConnectionState::Connecting,
        SessionPhase::Reconnecting => ConnectionState::Reconnecting,
        // Switch は handshake で player 番号を決めるまで入力を受け付けないので、player 番号が無い間は再接続の途中とする。
        // こちらから再接続すると、session は決まるのを待たずに connected にする
        SessionPhase::Connected if session.player.is_none() => ConnectionState::Reconnecting,
        SessionPhase::Connected => ConnectionState::Connected,
        SessionPhase::Disconnected => ConnectionState::Disconnected,
        SessionPhase::Crashed(_) => ConnectionState::Crashed,
    }
}

/// session の状態の写しから決めた、こちらからの再接続の試行の結果。結果が出ていなければ None。試行に失敗した session は待ち受けを
/// 続けるので、その後の接続と失敗は試行の結果に含めない。
fn reconnect_result(session: &SessionState) -> Option<ReconnectResult> {
    if session.reconnect_failed {
        Some(if session.reconnect_accepted {
            ReconnectResult::Dropped
        } else {
            ReconnectResult::NotAccepted
        })
    } else if session.player.is_some() {
        // 接続が切れるか session が失敗した後も、player は残る
        Some(ReconnectResult::Connected)
    } else if matches!(session.phase, SessionPhase::Crashed(_)) {
        Some(ReconnectResult::Crashed)
    } else {
        None
    }
}

/// `cycles` 周期分の入力を送る時間。
fn input_duration(cycles: u64) -> Duration {
    Duration::from_secs(cycles) / CYCLES_PER_SECOND
}

fn new_input_id() -> String {
    let bytes: [u8; 24] = rand::rng().random();
    bytes.iter().fold(String::new(), |mut id, byte| {
        let _ = write!(id, "{byte:02x}");
        id
    })
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// 自動の再接続を続けられない失敗。非 0 で終了し、systemd に API ごと起動し直させる (unit の Restart=on-failure)。
fn fatal(message: &str) -> ! {
    error!("{message}; exiting so that systemd restarts the API");
    std::process::exit(1);
}
