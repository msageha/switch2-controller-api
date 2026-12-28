//! Bluetooth の向こう側 (bluetoothd・kernel・Switch) との境界。
//!
//! [`crate::controller::Controller`] は、ここの trait を通して Bluetooth を操作する。本番は [`crate::system`] が実装し、
//! テストは偽物を渡す。

use std::fmt::{self, Write as _};
use std::io;
use std::str::FromStr;
use std::sync::OnceLock;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::errors::AdapterUnavailableError;
use crate::input_macro::Macro;

/// Bluetooth の address。表記は `AA:BB:CC:DD:EE:FF` (英字は大文字)。
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Address([u8; 6]);

impl Address {
    /// 表記の順の 6 byte。
    pub fn octets(self) -> [u8; 6] {
        self.0
    }

    /// MGMT と HCI の byte 順 (逆順) の address から作る。
    pub fn from_le_bytes(mut octets: [u8; 6]) -> Self {
        octets.reverse();
        Self(octets)
    }

    /// MGMT と HCI の byte 順 (逆順) の address。
    pub fn to_le_bytes(self) -> [u8; 6] {
        let mut octets = self.0;
        octets.reverse();
        octets
    }
}

/// 16 進 2 桁を `:` で区切って 6 つ並べた形でない address。
#[derive(Debug, thiserror::Error)]
#[error("a Bluetooth address must be six pairs of hexadecimal digits separated by ':' (e.g. AA:BB:CC:DD:EE:FF)")]
pub struct InvalidAddressError;

impl FromStr for Address {
    type Err = InvalidAddressError;

    /// 大文字と小文字を問わずに読む。
    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let mut octets = [0; 6];
        let mut parts = text.split(':');
        for octet in &mut octets {
            let part = parts.next().ok_or(InvalidAddressError)?;
            if part.len() != 2 || !part.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                return Err(InvalidAddressError);
            }
            *octet = u8::from_str_radix(part, 16).map_err(|_| InvalidAddressError)?;
        }
        if parts.next().is_some() {
            return Err(InvalidAddressError);
        }
        Ok(Self(octets))
    }
}

impl fmt::Display for Address {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (index, octet) in self.0.iter().enumerate() {
            if index > 0 {
                formatter.write_str(":")?;
            }
            write!(formatter, "{octet:02X}")?;
        }
        Ok(())
    }
}

impl fmt::Debug for Address {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, formatter)
    }
}

impl Serialize for Address {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Address {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        text.parse().map_err(serde::de::Error::custom)
    }
}

/// BlueZ のアダプタ。
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Adapter {
    /// D-Bus の path (`/org/bluez/hciN`)
    pub path: String,
    pub address: Address,
}

impl Adapter {
    /// kernel のアダプタの番号 (path の hciN の N)。
    ///
    /// # Panics
    ///
    /// path が `/org/bluez/hciN` の形でない。BlueZ はアダプタをこの形の path に置く。
    pub fn index(&self) -> u16 {
        self.path
            .strip_prefix("/org/bluez/hci")
            .and_then(|number| number.parse().ok())
            .unwrap_or_else(|| panic!("unexpected BlueZ adapter path {}", self.path))
    }
}

/// BlueZ が知っている機器。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Device {
    pub address: Address,
    pub paired: bool,
    /// link key を BlueZ が保存しているか
    pub bonded: bool,
    pub connected: bool,
}

/// BlueZ が D-Bus に出しているアダプタと機器。
#[derive(Clone, Debug, Default)]
pub struct BluezObjects {
    pub adapters: Vec<Adapter>,
    pub devices: Vec<Device>,
}

/// ペアリングで決まった BR/EDR の link key。
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkKey {
    /// link key の種類 (HCI の Key_Type)
    #[serde(deserialize_with = "deserialize_key_type")]
    pub key_type: u8,
    /// link key の 16 byte (HCI と同じ byte 順)。file には 16 進の大文字で書く
    #[serde(serialize_with = "serialize_key_value", deserialize_with = "deserialize_key_value")]
    pub value: [u8; 16],
    /// ペアリングで使った PIN の長さ。PIN を使わなければ 0
    #[serde(deserialize_with = "deserialize_pin_length")]
    pub pin_length: u8,
}

impl LinkKey {
    /// kernel が Load Link Keys で受け付ける link key の種類の上限
    pub const MAX_KEY_TYPE: u8 = 0x08;
}

// file を読めないときの message (journal に出す) に、link key の値を含めない
impl fmt::Debug for LinkKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("LinkKey")
            .field("key_type", &self.key_type)
            .field("pin_length", &self.pin_length)
            .finish_non_exhaustive()
    }
}

fn deserialize_key_type<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u8, D::Error> {
    let key_type = u8::deserialize(deserializer)?;
    if key_type > LinkKey::MAX_KEY_TYPE {
        return Err(serde::de::Error::custom(format!(
            "key_type must be at most {}",
            LinkKey::MAX_KEY_TYPE
        )));
    }
    Ok(key_type)
}

fn deserialize_pin_length<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u8, D::Error> {
    let pin_length = u8::deserialize(deserializer)?;
    if pin_length > 16 {
        return Err(serde::de::Error::custom("pin_length must be at most 16"));
    }
    Ok(pin_length)
}

fn serialize_key_value<S: Serializer>(value: &[u8; 16], serializer: S) -> Result<S::Ok, S::Error> {
    let hex = value.iter().fold(String::new(), |mut hex, byte| {
        let _ = write!(hex, "{byte:02X}");
        hex
    });
    serializer.serialize_str(&hex)
}

fn deserialize_key_value<'de, D: Deserializer<'de>>(deserializer: D) -> Result<[u8; 16], D::Error> {
    // serde の誤りの message は値を含みうるので、値を含めない message にする
    let invalid = || serde::de::Error::custom("value must be 32 upper-case hexadecimal digits");
    let text = String::deserialize(deserializer).map_err(|_: D::Error| invalid())?;
    let digits = text.as_bytes();
    if digits.len() != 32
        || !digits
            .iter()
            .all(|digit| digit.is_ascii_digit() || (b'A'..=b'F').contains(digit))
    {
        return Err(invalid());
    }
    let mut value = [0; 16];
    for (byte, pair) in value.iter_mut().zip(digits.chunks(2)) {
        let pair = std::str::from_utf8(pair).map_err(|_| invalid())?;
        *byte = u8::from_str_radix(pair, 16).map_err(|_| invalid())?;
    }
    Ok(value)
}

/// kernel が持つ link key の変化。
#[derive(Clone, Debug)]
pub struct LinkKeyEvent {
    pub adapter_index: u16,
    pub address: Address,
    /// ペアリングで決まった key。None なら、kernel が key を消した (Unpair Device。bluetoothd は一時のペアリングを、接続が
    /// 切れると解く)
    pub key: Option<LinkKey>,
}

/// controller の session (Switch と HID で話す thread) の段階。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionPhase {
    /// アダプタを設定している
    Initializing,
    /// Switch からの接続を待ち受けている
    Connecting,
    /// 待ち受けに接続した Switch と handshake をしている。終えると connected、途中で切れると connecting、期限までに終えなければ
    /// crashed に移る
    Handshaking,
    /// こちらから Switch へ接続している
    Reconnecting,
    /// Switch と接続している
    Connected,
    /// Switch が player 番号を決めた接続が切れて、session が終わった (Switch のスリープ等)
    Disconnected,
    /// session が失敗で終わった。理由を持つ
    Crashed(String),
}

/// controller の session の状態の写し。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionState {
    pub phase: SessionPhase,
    /// Switch が割り当てた player 番号 (1〜4)。接続している間だけ更新する
    pub player: Option<u8>,
    /// 待ち受けで最初に接続を受けた Switch
    pub first_connection: Option<Address>,
    /// 最後に実行し終えた入力の ID と、終えた時刻 ([`Clock::now`])
    pub finished_input: Option<(String, Duration)>,
    /// こちらからの再接続で、Switch が HID の control channel の接続を受けた。その後に失敗しても、Switch は起きている
    pub reconnect_accepted: bool,
    /// こちらからの再接続が、Switch が player 番号を決める前に失敗した。その後の待ち受けで接続しても残る
    pub reconnect_failed: bool,
    /// 待ち受けに接続した Switch と handshake を始めた回数。handshake が切れると待ち受けを作り直すが、見張りが handshake
    /// の phase を読み損ねても作り直したことを見分けられるよう、phase とは別に数える
    pub handshakes: u32,
}

impl SessionState {
    /// 作り始めの session の状態。
    pub fn initializing() -> Self {
        Self {
            phase: SessionPhase::Initializing,
            player: None,
            first_connection: None,
            finished_input: None,
            reconnect_accepted: false,
            reconnect_failed: false,
            handshakes: 0,
        }
    }
}

/// session が接続する Switch。session は対象と別の Switch からの接続を handshake の前に切り、対象とだけ接続する。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionTarget {
    /// どの Switch からの接続も待ち受ける (ペアリング)。最初に接続した Switch を対象とする
    AnySwitch,
    /// 対象の Switch からの接続を待ち受ける
    Listen(Address),
    /// 対象の Switch へこちらから接続し、できなければ待ち受ける。Switch が player 番号を決める前に接続を切ったときも、
    /// できなかったものとして待ち受ける
    Reconnect(Address),
}

impl SessionTarget {
    /// 接続を受ける Switch。ペアリングの待ち受けでは、まだ決まっていない (None)。
    pub fn address(self) -> Option<Address> {
        match self {
            Self::AnySwitch => None,
            Self::Listen(address) | Self::Reconnect(address) => Some(address),
        }
    }
}

/// session に送る命令。session は Switch との 1 回の接続の間だけ続くので、切断の前に作った命令は再接続の後の session に
/// 届かない。
#[derive(Clone, Debug)]
pub enum SessionCommand {
    /// 入力の列に積む
    Input { id: String, input: Macro },
    /// 実行中と待ち行列の入力を捨て、押している入力を離す。離した状態で待つ入力を `id` で積む
    Clear { id: String },
}

/// Switch と HID で話す controller の session。
pub trait Session: Send {
    fn state(&self) -> SessionState;

    fn send(&self, command: SessionCommand);

    /// session を終え、終わるまで待つ。終わったときの状態を返す。
    fn stop(self: Box<Self>) -> SessionState;
}

/// kernel の link key の変化を、起きた順に返す。
pub trait LinkKeyEvents: Send {
    /// 次の変化。`closing` が立った後は、それまでに届いた変化を返し切ってから None を返す。立つまでは届くまで待つ。
    ///
    /// # Errors
    ///
    /// kernel から読めない。
    fn next(&mut self, closing: &AtomicBool) -> io::Result<Option<LinkKeyEvent>>;
}

/// Bluetooth の操作。
pub trait Bluetooth: Send + Sync {
    /// BlueZ が出しているアダプタと機器。
    ///
    /// # Errors
    ///
    /// bluetoothd に問い合わせられない (数秒で打ち切る)。
    fn objects(&self) -> Result<BluezObjects, AdapterUnavailableError>;

    /// ペアリングを確認の手順なしで承認する agent を BlueZ に登録する。登録はこの値が残る間続く。
    ///
    /// # Errors
    ///
    /// bluetoothd に登録できない。
    fn register_agent(&self) -> Result<(), AdapterUnavailableError>;

    /// `adapter_index` のアダプタと `address` の機器の接続 (ACL) が残っていれば切る。
    ///
    /// # Errors
    ///
    /// kernel に命令を送れないか、kernel が期限までに切れない。
    fn disconnect(&self, adapter_index: u16, address: Address) -> Result<(), AdapterUnavailableError>;

    /// kernel が持つ `adapter_index` のアダプタの link key の一覧を、`address` の機器の `key` だけにする。
    ///
    /// # Errors
    ///
    /// kernel に命令を送れないか、kernel が key を受け付けない。
    fn load_link_key(&self, adapter_index: u16, address: Address, key: &LinkKey)
    -> Result<(), AdapterUnavailableError>;

    /// kernel の link key の変化を受け取り始める。
    ///
    /// # Errors
    ///
    /// 受け取るのに要る権限 (CAP_NET_ADMIN) が無いか、kernel の socket を開けない。
    fn link_key_events(&self) -> io::Result<Box<dyn LinkKeyEvents>>;

    /// `adapter` を [`Bluetooth::reset_adapter`] でリセットできるかを、リセットせずに確かめる。
    ///
    /// # Errors
    ///
    /// アダプタが USB の機器でないか、リセットする権限が無い (USB の device node に書き込めない)。
    fn check_adapter_reset(&self, adapter: &Adapter) -> Result<(), AdapterUnavailableError>;

    /// `adapter` を USB でリセットし、アダプタに firmware を読み込み直させる。アダプタは一度消えてから現れ直し、kernel の
    /// 番号 (hciN) と BlueZ の path は変わりうる。driver が firmware を読み込み直せなければ、エラーを返さないまま BlueZ に
    /// 現れない。
    ///
    /// # Errors
    ///
    /// アダプタが USB の機器でないか、リセットする権限が無い (USB の device node に書き込めない) か、kernel がリセットに失敗した。
    fn reset_adapter(&self, adapter: &Adapter) -> Result<(), AdapterUnavailableError>;

    /// `adapter` で、`target` に接続する Pro Controller の session を始める。session は initializing から始まる。
    ///
    /// # Errors
    ///
    /// session の thread を作れない。
    fn start_session(&self, adapter: &Adapter, target: SessionTarget) -> io::Result<Box<dyn Session>>;
}

/// 経過時間を測る時計。
pub trait Clock: Send + Sync {
    /// 決まった時点からの経過時間。process の中で単調に増える。
    fn now(&self) -> Duration;

    fn sleep(&self, duration: Duration);
}

/// 実際の時間で進む [`Clock`]。
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Duration {
        static EPOCH: OnceLock<Instant> = OnceLock::new();
        EPOCH.get_or_init(Instant::now).elapsed()
    }

    fn sleep(&self, duration: Duration) {
        std::thread::sleep(duration);
    }
}
