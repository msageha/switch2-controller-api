//! 環境変数から読む設定。起動時に検証し、不正なら起動しない。

use std::collections::BTreeSet;
use std::net::IpAddr;
use std::path::PathBuf;
use std::time::Duration;

use crate::bluetooth::Address;

/// controller を作り直す間隔の下限。短いと、controller の作り直し (アダプタの設定) が続き、link key のある Switch の
/// 待ち受けが開いている時間も短くなって本体からの接続と handshake (通常は数秒) を作り直しで切りやすくなる
pub const MIN_RETRY_INTERVAL: Duration = Duration::from_secs(10);

#[derive(Clone, Debug)]
pub struct Settings {
    /// 再接続の対象が決まっていないとき (state_directory に残した対象が無いとき) に、対象にする Switch。
    /// 対象を残した後は、/api/pair の後に最初に接続した Switch か /api/reconnect で渡した address が対象になり、この設定は
    /// 使わない
    pub switch_address: Option<Address>,
    /// Switch に接続できないときに controller を作り直す間隔 (MIN_RETRY_INTERVAL 以上)。link key のある Switch へは
    /// こちらから再接続し (失敗した直後は MIN_RETRY_INTERVAL の間隔から始め、続けて失敗するたびに倍にしてこの値まで延ばす)、
    /// 無い Switch には待ち受けを作り直す (待ち受けている間は作り直さない)
    pub retry_interval: Duration,
    /// 再接続の対象と mode と、対象とのペアリングで決まった link key を残し、API が起動し直しても使う directory。
    /// systemd の unit の StateDirectory= が設定する。無ければ残さない
    pub state_directory: Option<PathBuf>,
    /// IP アドレスと localhost のほかに受け付ける、API の URL のホスト名 (小文字、末尾の dot を除く)。DNS rebinding を
    /// 防ぐため、ここに無い名前の Host を付けた要求は断る
    pub allowed_hosts: BTreeSet<String>,
    /// X-Forwarded-Proto を信じる接続元 (TLS を終える reverse proxy)
    pub forwarded_allow_ips: ForwardedAllowIps,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            switch_address: None,
            retry_interval: Duration::from_secs(60),
            state_directory: None,
            allowed_hosts: BTreeSet::new(),
            forwarded_allow_ips: ForwardedAllowIps::Networks(vec![IpNetwork {
                address: IpAddr::from([127, 0, 0, 1]),
                prefix: 32,
            }]),
        }
    }
}

/// X-Forwarded-Proto を信じる接続元。
#[derive(Clone, Debug)]
pub enum ForwardedAllowIps {
    /// どこからの接続も信じる (`*`)
    Any,
    Networks(Vec<IpNetwork>),
}

impl ForwardedAllowIps {
    pub fn allows(&self, peer: IpAddr) -> bool {
        match self {
            Self::Any => true,
            Self::Networks(networks) => networks.iter().any(|network| network.contains(peer)),
        }
    }
}

/// IP アドレスの範囲 (`192.0.2.0/24`)。prefix を省いた address は、その address だけ。
#[derive(Clone, Debug)]
pub struct IpNetwork {
    address: IpAddr,
    prefix: u8,
}

impl IpNetwork {
    fn parse(text: &str) -> Option<Self> {
        let (address, prefix) = match text.split_once('/') {
            Some((address, prefix)) => (address.parse::<IpAddr>().ok()?, Some(prefix.parse().ok()?)),
            None => (text.parse::<IpAddr>().ok()?, None),
        };
        let bits = if address.is_ipv4() { 32 } else { 128 };
        let network = Self {
            address,
            prefix: prefix.unwrap_or(bits),
        };
        // 範囲の外の bit を立てた address (192.0.2.10/24 等) は、address と範囲のどちらを意図したか分からないので受け付けない
        (network.prefix <= bits && network.has_no_host_bits()).then_some(network)
    }

    /// address の、範囲の外の bit が 0 か。
    fn has_no_host_bits(&self) -> bool {
        let octets = match self.address {
            IpAddr::V4(address) => address.octets().to_vec(),
            IpAddr::V6(address) => address.octets().to_vec(),
        };
        let mut remaining = u32::from(self.prefix);
        octets.iter().all(|octet| {
            let bits = remaining.min(8);
            remaining -= bits;
            let mask = if bits == 0 { 0 } else { 0xFFu8 << (8 - bits) };
            octet & !mask == 0
        })
    }

    fn contains(&self, peer: IpAddr) -> bool {
        // IPv4 の接続を IPv6 の socket で受けると、接続元は IPv4-mapped の address になる
        let peer = peer.to_canonical();
        match (self.address, peer) {
            (IpAddr::V4(network), IpAddr::V4(peer)) => prefix_matches(&network.octets(), &peer.octets(), self.prefix),
            (IpAddr::V6(network), IpAddr::V6(peer)) => prefix_matches(&network.octets(), &peer.octets(), self.prefix),
            _ => false,
        }
    }
}

fn prefix_matches(network: &[u8], peer: &[u8], prefix: u8) -> bool {
    let mut remaining = u32::from(prefix);
    for (network, peer) in network.iter().zip(peer) {
        let bits = remaining.min(8);
        if bits == 0 {
            break;
        }
        let mask = 0xFFu8 << (8 - bits);
        if network & mask != peer & mask {
            return false;
        }
        remaining -= bits;
    }
    true
}

/// 設定の誤り。どの環境変数のどんな誤りかを示す。
#[derive(Debug, thiserror::Error)]
#[error("invalid setting {name}: {reason}")]
pub struct InvalidSettingError {
    name: &'static str,
    reason: String,
}

impl Settings {
    /// 環境変数から読む。値を空にした変数 (env file の `SWITCH_ADDRESS=` 等) は、省いたときと同じく既定値にする。
    ///
    /// # Errors
    ///
    /// 値が誤っている。
    pub fn from_env() -> Result<Self, InvalidSettingError> {
        Self::from_variables(|name| std::env::var(name).ok())
    }

    /// `variable` が返す環境変数から読む。値を空にした変数は、省いたときと同じく既定値にする。
    ///
    /// # Errors
    ///
    /// 値が誤っている。
    pub fn from_variables(variable: impl Fn(&str) -> Option<String>) -> Result<Self, InvalidSettingError> {
        let read = |name: &str| variable(name).filter(|value| !value.is_empty());
        let mut settings = Self::default();
        if let Some(value) = read("SWITCH_ADDRESS") {
            settings.switch_address =
                Some(
                    value
                        .parse()
                        .map_err(|error: crate::bluetooth::InvalidAddressError| InvalidSettingError {
                            name: "SWITCH_ADDRESS",
                            reason: error.to_string(),
                        })?,
                );
        }
        if let Some(value) = read("RETRY_INTERVAL") {
            let invalid = || InvalidSettingError {
                name: "RETRY_INTERVAL",
                reason: format!(
                    "expected a number of seconds of at least {}",
                    MIN_RETRY_INTERVAL.as_secs()
                ),
            };
            let seconds: f64 = value.trim().parse().map_err(|_| invalid())?;
            if !seconds.is_finite() || seconds < MIN_RETRY_INTERVAL.as_secs_f64() {
                return Err(invalid());
            }
            // Duration で表せないほど長い間隔は、表せる最長にする (どちらも実際には作り直さない)
            settings.retry_interval = Duration::try_from_secs_f64(seconds).unwrap_or(Duration::MAX);
        }
        settings.state_directory = read("STATE_DIRECTORY").map(PathBuf::from);
        if let Some(value) = read("ALLOWED_HOSTS") {
            settings.allowed_hosts = parse_allowed_hosts(&value)?;
        }
        if let Some(value) = read("FORWARDED_ALLOW_IPS") {
            settings.forwarded_allow_ips = parse_forwarded_allow_ips(&value)?;
        }
        Ok(settings)
    }
}

/// カンマ区切りのホスト名。Host と同じく、小文字にそろえ (ホスト名は大文字と小文字を区別しない)、末尾の dot (同じ名前の
/// FQDN 表記) を外す。
fn parse_allowed_hosts(value: &str) -> Result<BTreeSet<String>, InvalidSettingError> {
    let mut names = BTreeSet::new();
    for written in value.split(',') {
        let written = written.trim();
        if written.is_empty() {
            continue;
        }
        let lowered = written.to_lowercase();
        let name = lowered.strip_suffix('.').unwrap_or(&lowered);
        // port や scheme を付けた名前は Host のホスト名と一致せず、その名前で接続した要求がすべて 400 になるので、起動時に弾く
        let is_host_name = !name.is_empty()
            && name.split('.').all(|label| {
                !label.is_empty()
                    && label
                        .bytes()
                        .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
            });
        if !is_host_name {
            return Err(InvalidSettingError {
                name: "ALLOWED_HOSTS",
                reason: format!("{written:?} is not a host name; write names only, without a port, a scheme or a path"),
            });
        }
        names.insert(name.to_owned());
    }
    Ok(names)
}

fn parse_forwarded_allow_ips(value: &str) -> Result<ForwardedAllowIps, InvalidSettingError> {
    // すべての接続元を信じるのは、値全体が `*` のときだけ。ほかの値と並べた `*` は誤りにする
    if value.trim() == "*" {
        return Ok(ForwardedAllowIps::Any);
    }
    let mut networks = Vec::new();
    for written in value.split(',').map(str::trim).filter(|written| !written.is_empty()) {
        networks.push(IpNetwork::parse(written).ok_or_else(|| InvalidSettingError {
            name: "FORWARDED_ALLOW_IPS",
            reason: format!("{written:?} is not an IP address or network"),
        })?);
    }
    Ok(ForwardedAllowIps::Networks(networks))
}
