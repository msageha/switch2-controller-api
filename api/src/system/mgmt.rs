//! Linux kernel の Bluetooth の管理 interface (MGMT) で、ペアリングで決まった link key を受け取って kernel に戻し、Switch との
//! 接続を切る。
//!
//! Switch 2 はペアリングで No Bonding を指定するので、kernel は link key を一時のものとして接続が切れると消し、bluetoothd も
//! 保存しない。Switch 2 は key を覚えているので、API が受け取った key を残して接続の前に kernel に戻せば、認証できる。
//! kernel は link key を CAP_NET_ADMIN を持つ socket (trusted) にしか知らせず、命令もその socket でしか受け付けない。

use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use tracing::warn;

use crate::bluetooth::{Address, LinkKey, LinkKeyEvent, LinkKeyEvents};
use crate::errors::AdapterUnavailableError;
use crate::system::socket::{HCI_CHANNEL_CONTROL, HCI_DEV_NONE, HciSocket};

const CAP_NET_ADMIN: u32 = 12;
/// MGMT の packet の header: 命令か event の code・アダプタの番号・parameter の長さ (いずれも little endian)
const HEADER_SIZE: usize = 6;
const EV_COMMAND_COMPLETE: u16 = 0x0001;
const EV_COMMAND_STATUS: u16 = 0x0002;
const EV_NEW_LINK_KEY: u16 = 0x0009;
const EV_DEVICE_UNPAIRED: u16 = 0x0016;
const OP_LOAD_LINK_KEYS: u16 = 0x0012;
const OP_DISCONNECT: u16 = 0x0014;
const STATUS_SUCCESS: u8 = 0x00;
const STATUS_NOT_CONNECTED: u8 = 0x02;
const STATUS_DISCONNECTED: u8 = 0x0E;
const STATUS_NOT_POWERED: u8 = 0x0F;
const ADDRESS_TYPE_BR_EDR: u8 = 0;
/// kernel が Load Link Keys で受け付けても捨てる debug combination key
const DEBUG_COMBINATION_KEY: u8 = 0x03;
/// kernel は MGMT の命令にすぐ応答する。切断の命令には相手との接続が切れてから応答し、相手が応答しなければ 2 秒で打ち切って
/// 応答するので、それより長く待つ
const COMMAND_TIMEOUT: Duration = Duration::from_secs(5);
/// 受け取る packet の上限。link key の event (32 byte) より長い event は使わないので、切り詰められてもよい
const PACKET_SIZE: usize = 1024;
/// link key の変化を待つ間に、受け取りをやめる指示を見る間隔
const CLOSE_POLL: Duration = Duration::from_secs(1);

/// kernel の link key の変化を、MGMT の socket から読む。
pub struct ManagementEvents {
    socket: HciSocket,
}

impl ManagementEvents {
    /// # Errors
    ///
    /// CAP_NET_ADMIN が無い (kernel は key を知らせない) か、MGMT の socket を開けない (kernel が Bluetooth に対応していない等)。
    pub fn open() -> io::Result<Self> {
        Ok(Self {
            socket: open_control_socket()?,
        })
    }
}

impl LinkKeyEvents for ManagementEvents {
    fn next(&mut self, closing: &AtomicBool) -> io::Result<Option<LinkKeyEvent>> {
        let mut packet = [0; PACKET_SIZE];
        loop {
            let closed = closing.load(Ordering::SeqCst);
            // 受け取りをやめた後は、それまでに届いた event を読み切ってから終える (終わる間際にペアリングで決まった key も
            // 残すため)
            let timeout = if closed { Duration::ZERO } else { CLOSE_POLL };
            let Some(length) = self.socket.recv(&mut packet, timeout)? else {
                if closed {
                    return Ok(None);
                }
                continue;
            };
            if let Some(event) = parse_event(&packet[..length]) {
                return Ok(Some(event));
            }
        }
    }
}

fn parse_event(packet: &[u8]) -> Option<LinkKeyEvent> {
    let code = u16::from_le_bytes([*packet.first()?, *packet.get(1)?]);
    let adapter_index = u16::from_le_bytes([*packet.get(2)?, *packet.get(3)?]);
    let parameters = packet.get(HEADER_SIZE..)?;
    match code {
        EV_DEVICE_UNPAIRED => {
            // struct mgmt_addr_info: 相手の address (逆順)・address の種類
            let address = Address::from_le_bytes(parameters.get(..6)?.try_into().ok()?);
            (*parameters.get(6)? == ADDRESS_TYPE_BR_EDR).then_some(LinkKeyEvent {
                adapter_index,
                address,
                key: None,
            })
        }
        EV_NEW_LINK_KEY => {
            // store hint (1 byte) の後に struct mgmt_link_key_info: mgmt_addr_info・key の種類・key・PIN の長さ
            let info = parameters.get(1..1 + 25)?;
            let address = Address::from_le_bytes(info[..6].try_into().ok()?);
            if info[6] != ADDRESS_TYPE_BR_EDR {
                return None;
            }
            let key_type = info[7];
            if key_type > LinkKey::MAX_KEY_TYPE || key_type == DEBUG_COMBINATION_KEY {
                // 残しても kernel に戻せないので、再接続には使えない
                warn!("ignored the link key for {address}: the kernel does not restore keys of type 0x{key_type:02x}");
                return None;
            }
            Some(LinkKeyEvent {
                adapter_index,
                address,
                key: Some(LinkKey {
                    key_type,
                    value: info[8..24].try_into().ok()?,
                    pin_length: info[24],
                }),
            })
        }
        _ => None,
    }
}

/// kernel が持つ `adapter_index` のアダプタの link key の一覧を、`address` の機器の `key` だけにする。
///
/// kernel は一覧を置き換えるので、ほかの機器の key は bluetoothd が起動し直すまで使えなくなる (アダプタはこの API の専用)。
pub fn load_link_key(adapter_index: u16, address: Address, key: &LinkKey) -> Result<(), AdapterUnavailableError> {
    // debug key を使わない (1 byte)・key の数 (2 byte) の後に struct mgmt_link_key_info
    let mut parameters = vec![0, 1, 0];
    parameters.extend_from_slice(&address.to_le_bytes());
    parameters.extend_from_slice(&[ADDRESS_TYPE_BR_EDR, key.key_type]);
    parameters.extend_from_slice(&key.value);
    parameters.push(key.pin_length);
    let status = run_command(adapter_index, OP_LOAD_LINK_KEYS, &parameters, "restore the link key")?;
    if status != STATUS_SUCCESS {
        return Err(AdapterUnavailableError(format!(
            "cannot restore the link key: the kernel answered MGMT status 0x{status:02x}"
        )));
    }
    Ok(())
}

/// `adapter_index` のアダプタと `address` の機器の接続 (ACL) が残っていれば切る。kernel は接続が切れてから応答する。
pub fn disconnect(adapter_index: u16, address: Address) -> Result<(), AdapterUnavailableError> {
    let mut parameters = address.to_le_bytes().to_vec();
    parameters.push(ADDRESS_TYPE_BR_EDR);
    let status = run_command(
        adapter_index,
        OP_DISCONNECT,
        &parameters,
        &format!("disconnect {address}"),
    )?;
    // 接続が無いとき (MGMT の仕様は Not Connected、kernel 6.12 は Disconnected を返す) と、電源の入っていないアダプタ
    // (接続が無い) は、切るものが無い
    if ![
        STATUS_SUCCESS,
        STATUS_NOT_CONNECTED,
        STATUS_DISCONNECTED,
        STATUS_NOT_POWERED,
    ]
    .contains(&status)
    {
        return Err(AdapterUnavailableError(format!(
            "cannot disconnect {address}: the kernel answered MGMT status 0x{status:02x}"
        )));
    }
    Ok(())
}

/// MGMT の命令を送り、kernel が返した status を返す。誤りの message は `action` で始まる。
fn run_command(
    adapter_index: u16,
    opcode: u16,
    parameters: &[u8],
    action: &str,
) -> Result<u8, AdapterUnavailableError> {
    let fail = |reason: &dyn std::fmt::Display| AdapterUnavailableError(format!("cannot {action}: {reason}"));
    let control = open_control_socket().map_err(|error| fail(&error))?;
    let deadline = Instant::now() + COMMAND_TIMEOUT;
    let mut packet = Vec::with_capacity(HEADER_SIZE + parameters.len());
    packet.extend_from_slice(&opcode.to_le_bytes());
    packet.extend_from_slice(&adapter_index.to_le_bytes());
    packet.extend_from_slice(&u16::try_from(parameters.len()).expect("parameters fit").to_le_bytes());
    packet.extend_from_slice(parameters);
    control.send(&packet).map_err(|error| fail(&error))?;
    let mut reply = [0; PACKET_SIZE];
    loop {
        // この socket にもほかの event が届くので、期限は応答の待ち全体にかける
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(fail(&"the kernel did not answer"));
        }
        let Some(length) = control.recv(&mut reply, remaining).map_err(|error| fail(&error))? else {
            continue;
        };
        let reply = &reply[..length];
        if reply.len() < HEADER_SIZE + 3 {
            continue;
        }
        let code = u16::from_le_bytes([reply[0], reply[1]]);
        let index = u16::from_le_bytes([reply[2], reply[3]]);
        // Command Complete・Command Status の parameter の先頭: 応答した命令の code と status
        let replied = u16::from_le_bytes([reply[HEADER_SIZE], reply[HEADER_SIZE + 1]]);
        if index == adapter_index && [EV_COMMAND_COMPLETE, EV_COMMAND_STATUS].contains(&code) && replied == opcode {
            return Ok(reply[HEADER_SIZE + 2]);
        }
    }
}

fn open_control_socket() -> io::Result<HciSocket> {
    // 権限が無くても bind はでき、kernel は key を黙って知らせず、戻す命令を断るだけなので、先に確かめる
    if !has_capability(CAP_NET_ADMIN)? {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "CAP_NET_ADMIN is required to receive and restore Bluetooth link keys",
        ));
    }
    HciSocket::open(HCI_DEV_NONE, HCI_CHANNEL_CONTROL)
}

fn has_capability(capability: u32) -> io::Result<bool> {
    let status = std::fs::read_to_string("/proc/self/status")?;
    Ok(status
        .lines()
        .find_map(|line| line.strip_prefix("CapEff:"))
        .and_then(|value| u64::from_str_radix(value.trim(), 16).ok())
        .is_some_and(|effective| effective >> capability & 1 == 1))
}
