//! systemd に service の状態を知らせる (sd_notify)。

use std::ffi::OsStr;
use std::io;
use std::os::linux::net::SocketAddrExt;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::{SocketAddr, UnixDatagram};

/// systemd の通知の socket。systemd の外で動かしているとき (既定値) は、通知を送らない。
#[derive(Clone, Debug, Default)]
pub struct Notifier {
    address: Option<SocketAddr>,
}

impl Notifier {
    /// systemd が環境変数 NOTIFY_SOCKET で渡した socket (`@` で始まれば abstract namespace の名前)。
    ///
    /// # Errors
    ///
    /// NOTIFY_SOCKET が socket の address にならない。
    pub fn from_env() -> io::Result<Self> {
        let Some(path) = std::env::var_os("NOTIFY_SOCKET").filter(|path| !path.is_empty()) else {
            return Ok(Self::default());
        };
        let path = path.as_bytes();
        let address = match path.strip_prefix(b"@") {
            Some(name) => SocketAddr::from_abstract_name(name)?,
            None => SocketAddr::from_pathname(OsStr::from_bytes(path))?,
        };
        Ok(Self { address: Some(address) })
    }

    /// `path` の socket に通知する。
    ///
    /// # Errors
    ///
    /// `path` が socket の address にならない。
    pub fn to_path(path: &std::path::Path) -> io::Result<Self> {
        Ok(Self {
            address: Some(SocketAddr::from_pathname(path)?),
        })
    }

    /// `state` (`READY=1` 等) を送る。
    ///
    /// # Errors
    ///
    /// 通知の socket に送れない。
    pub fn notify(&self, state: &str) -> io::Result<()> {
        let Some(address) = &self.address else {
            return Ok(());
        };
        UnixDatagram::unbound()?.send_to_addr(state.as_bytes(), address)?;
        Ok(())
    }
}
