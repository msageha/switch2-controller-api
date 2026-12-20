//! Linux の Bluetooth の socket (L2CAP と HCI)。標準ライブラリは AF_BLUETOOTH を扱わないので、libc で呼ぶ。

use std::io;
use std::mem;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::bluetooth::Address;

const BTPROTO_L2CAP: libc::c_int = 0;
const BTPROTO_HCI: libc::c_int = 1;
/// 待つ処理が、止める指示を見る間隔
const STOP_POLL: Duration = Duration::from_millis(100);

/// 待つ処理の失敗。
#[derive(Debug)]
pub enum WaitError {
    Stopped,
    Io(io::Error),
}

impl From<io::Error> for WaitError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// struct sockaddr_l2 (Linux の include/net/bluetooth/l2cap.h)
#[repr(C)]
#[derive(Clone, Copy)]
struct SockaddrL2 {
    family: libc::sa_family_t,
    /// little endian
    psm: u16,
    /// 逆順の address
    bdaddr: [u8; 6],
    cid: u16,
    bdaddr_type: u8,
}

/// struct sockaddr_hci (Linux の include/net/bluetooth/hci_sock.h)
#[repr(C)]
struct SockaddrHci {
    family: libc::sa_family_t,
    device: u16,
    channel: u16,
}

/// HCI の socket の channel
pub const HCI_CHANNEL_RAW: u16 = 0;
pub const HCI_CHANNEL_CONTROL: u16 = 3;
/// どのアダプタにも属さない HCI の socket (MGMT の socket の bind 先)
pub const HCI_DEV_NONE: u16 = 0xFFFF;

fn check(result: libc::c_int) -> io::Result<libc::c_int> {
    if result < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(result)
    }
}

fn new_socket(kind: libc::c_int, protocol: libc::c_int) -> io::Result<OwnedFd> {
    // SAFETY: socket(2) は引数を読むだけで、成功すると所有する fd を返す
    let fd = check(unsafe { libc::socket(libc::AF_BLUETOOTH, kind | libc::SOCK_CLOEXEC, protocol) })?;
    // SAFETY: fd は今作った socket で、ほかに所有者はいない
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// `fd` が `events` のどれかを満たすまで待つ。`stop` が立つと抜ける。
fn wait_for(fd: RawFd, events: libc::c_short, stop: &AtomicBool) -> Result<(), WaitError> {
    loop {
        if stop.load(Ordering::SeqCst) {
            return Err(WaitError::Stopped);
        }
        if poll(fd, events, STOP_POLL)? {
            return Ok(());
        }
    }
}

/// `fd` が `events` のどれかを満たすまで、最長 `timeout` 待つ。満たしたら true。
pub fn poll(fd: RawFd, events: libc::c_short, timeout: Duration) -> io::Result<bool> {
    let mut poll_fd = libc::pollfd { fd, events, revents: 0 };
    let milliseconds = libc::c_int::try_from(timeout.as_millis()).unwrap_or(libc::c_int::MAX);
    // SAFETY: poll_fd は呼び出しの間有効な 1 つの pollfd
    match check(unsafe { libc::poll(&raw mut poll_fd, 1, milliseconds) }) {
        Ok(ready) => Ok(ready > 0),
        Err(error) if error.kind() == io::ErrorKind::Interrupted => Ok(false),
        Err(error) => Err(error),
    }
}

fn set_nonblocking(fd: RawFd) -> io::Result<()> {
    // SAFETY: fcntl(2) は fd の flag を読み書きするだけ
    let flags = check(unsafe { libc::fcntl(fd, libc::F_GETFL) })?;
    // SAFETY: 同上
    check(unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) })?;
    Ok(())
}

/// HID の L2CAP の channel (SEQPACKET)。
pub struct L2capSocket(OwnedFd);

impl L2capSocket {
    /// 止める指示で待ちを抜けられるよう、non-blocking で作る。
    ///
    /// # Errors
    ///
    /// socket を作れない (kernel が Bluetooth に対応していない、ネットワーク名前空間を分けたコンテナ等)。
    pub fn new() -> io::Result<Self> {
        let socket = new_socket(libc::SOCK_SEQPACKET, BTPROTO_L2CAP)?;
        set_nonblocking(socket.as_raw_fd())?;
        Ok(Self(socket))
    }

    fn address(address: Option<Address>, psm: u16) -> SockaddrL2 {
        SockaddrL2 {
            family: libc::sa_family_t::try_from(libc::AF_BLUETOOTH).expect("AF_BLUETOOTH fits"),
            psm: psm.to_le(),
            bdaddr: address.map_or([0; 6], Address::to_le_bytes),
            cid: 0,
            bdaddr_type: 0,
        }
    }

    /// `address` (None なら全アダプタ) の `psm` に bind する。
    pub fn bind(&self, address: Option<Address>, psm: u16) -> io::Result<()> {
        let address = Self::address(address, psm);
        // SAFETY: address は sockaddr_l2 で、長さを正しく渡す
        check(unsafe { libc::bind(self.0.as_raw_fd(), (&raw const address).cast(), socklen::<SockaddrL2>()) })?;
        Ok(())
    }

    pub fn listen(&self) -> io::Result<()> {
        // SAFETY: listen(2) は fd を読むだけ
        check(unsafe { libc::listen(self.0.as_raw_fd(), 1) })?;
        Ok(())
    }

    /// 接続を受けるまで待ち、接続と相手の address を返す。`stop` が立つか、`on_wait` が誤りを返すと抜ける。`on_wait` は
    /// 待つ間に繰り返し呼ぶ。
    pub fn accept<E>(
        &self,
        stop: &AtomicBool,
        mut on_wait: impl FnMut() -> Result<(), E>,
    ) -> Result<Result<(Self, Address), E>, WaitError> {
        loop {
            if let Err(error) = on_wait() {
                return Ok(Err(error));
            }
            if stop.load(Ordering::SeqCst) {
                return Err(WaitError::Stopped);
            }
            if !poll(self.0.as_raw_fd(), libc::POLLIN, STOP_POLL)? {
                continue;
            }
            let mut peer = Self::address(None, 0);
            let mut length = socklen::<SockaddrL2>();
            // SAFETY: peer と length は sockaddr_l2 の領域とその長さ
            let fd = unsafe {
                libc::accept4(
                    self.0.as_raw_fd(),
                    (&raw mut peer).cast(),
                    &raw mut length,
                    libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK,
                )
            };
            match check(fd) {
                Ok(fd) => {
                    return Ok(Ok((
                        // SAFETY: fd は accept4 が返した、所有者のいない socket
                        Self(unsafe { OwnedFd::from_raw_fd(fd) }),
                        Address::from_le_bytes(peer.bdaddr),
                    )));
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                Err(error) => return Err(WaitError::Io(error)),
            }
        }
    }

    /// `address` の `psm` へ接続し、接続し終えるまで待つ。`stop` が立つと抜ける。
    pub fn connect(&self, address: Address, psm: u16, stop: &AtomicBool) -> Result<(), WaitError> {
        let target = Self::address(Some(address), psm);
        // SAFETY: target は sockaddr_l2 で、長さを正しく渡す
        let result = unsafe { libc::connect(self.0.as_raw_fd(), (&raw const target).cast(), socklen::<SockaddrL2>()) };
        match check(result) {
            Ok(_) => return Ok(()),
            Err(error) if error.raw_os_error() == Some(libc::EINPROGRESS) => {}
            Err(error) => return Err(WaitError::Io(error)),
        }
        wait_for(self.0.as_raw_fd(), libc::POLLOUT, stop)?;
        let mut error: libc::c_int = 0;
        let mut length = socklen::<libc::c_int>();
        // SAFETY: error と length は int の領域とその長さ
        check(unsafe {
            libc::getsockopt(
                self.0.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_ERROR,
                (&raw mut error).cast(),
                &raw mut length,
            )
        })?;
        if error != 0 {
            return Err(WaitError::Io(io::Error::from_raw_os_error(error)));
        }
        Ok(())
    }

    /// 送信の buffer を kernel の下限 (数 packet 分) まで小さくする。既定の大きさでは、Switch に送り切れない report が
    /// 溜まっても send が WouldBlock を返さず、後から積む入力が溜まった分だけ遅れて届く。
    pub fn minimize_send_buffer(&self) -> io::Result<()> {
        // kernel は下限より小さい値を下限に切り上げる
        let size: libc::c_int = 0;
        // SAFETY: size は int の領域で、長さを正しく渡す
        check(unsafe {
            libc::setsockopt(
                self.0.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_SNDBUF,
                (&raw const size).cast(),
                socklen::<libc::c_int>(),
            )
        })?;
        Ok(())
    }

    /// 届いている packet を 1 つ読む。届いていなければ None。
    pub fn try_recv(&self, buffer: &mut [u8]) -> io::Result<Option<usize>> {
        // SAFETY: buffer は書き込める領域とその長さ
        let length = unsafe { libc::recv(self.0.as_raw_fd(), buffer.as_mut_ptr().cast(), buffer.len(), 0) };
        if length < 0 {
            let error = io::Error::last_os_error();
            return if error.kind() == io::ErrorKind::WouldBlock {
                Ok(None)
            } else {
                Err(error)
            };
        }
        Ok(Some(usize::try_from(length).expect("recv returned a length")))
    }

    /// packet を 1 つ送る。送る余地が無ければ WouldBlock の誤り。
    pub fn send(&self, packet: &[u8]) -> io::Result<()> {
        // SAFETY: packet は読める領域とその長さ
        let length = unsafe {
            libc::send(
                self.0.as_raw_fd(),
                packet.as_ptr().cast(),
                packet.len(),
                libc::MSG_NOSIGNAL,
            )
        };
        if length < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

/// HCI の socket。アダプタへの raw の命令 (channel RAW) と、kernel の Bluetooth の管理 interface (MGMT、channel CONTROL) に使う。
pub struct HciSocket(OwnedFd);

impl HciSocket {
    pub fn open(device: u16, channel: u16) -> io::Result<Self> {
        let socket = new_socket(libc::SOCK_RAW, BTPROTO_HCI)?;
        let address = SockaddrHci {
            family: libc::sa_family_t::try_from(libc::AF_BLUETOOTH).expect("AF_BLUETOOTH fits"),
            device,
            channel,
        };
        // SAFETY: address は sockaddr_hci で、長さを正しく渡す
        check(unsafe {
            libc::bind(
                socket.as_raw_fd(),
                (&raw const address).cast(),
                socklen::<SockaddrHci>(),
            )
        })?;
        Ok(Self(socket))
    }

    pub fn send(&self, packet: &[u8]) -> io::Result<()> {
        // SAFETY: packet は読める領域とその長さ
        let length = unsafe { libc::send(self.0.as_raw_fd(), packet.as_ptr().cast(), packet.len(), 0) };
        if length < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// packet を 1 つ読む。最長 `timeout` 待ち、届かなければ None。
    pub fn recv(&self, buffer: &mut [u8], timeout: Duration) -> io::Result<Option<usize>> {
        if !poll(self.0.as_raw_fd(), libc::POLLIN, timeout)? {
            return Ok(None);
        }
        // SAFETY: buffer は書き込める領域とその長さ
        let length = unsafe { libc::recv(self.0.as_raw_fd(), buffer.as_mut_ptr().cast(), buffer.len(), 0) };
        if length < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Some(usize::try_from(length).expect("recv returned a length")))
    }
}

fn socklen<T>() -> libc::socklen_t {
    libc::socklen_t::try_from(mem::size_of::<T>()).expect("a socket address fits in socklen_t")
}
