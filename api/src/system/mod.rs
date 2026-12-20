//! Linux の Bluetooth (bluetoothd の D-Bus、kernel の MGMT、L2CAP・HCI の socket) で [`Bluetooth`] を実装する。
//!
//! Pro Controller の模倣 (session・protocol・input) は nuxbt (<https://github.com/hannahbee91/nuxbt>、MIT License。
//! 著作権の表示は NUXBT-LICENSE) の実装を移植したもの。

mod dbus;
mod input;
mod mgmt;
mod protocol;
mod session;
mod socket;
mod usb;

use std::io;
use std::sync::OnceLock;
use std::time::Duration;

use crate::bluetooth::{Adapter, Address, Bluetooth, BluezObjects, LinkKey, LinkKeyEvents, Session, SessionTarget};
use crate::errors::AdapterUnavailableError;
use dbus::Bus;

/// bluetoothd は通常すぐ応答する。応答しないときに D-Bus の既定 (25 秒) まで待つと、/api/status の応答と、lock を持ったまま
/// 行う問い合わせ (再接続の判断、controller を作るときのアダプタの検索) がその間止まる
const QUERY_TIMEOUT: Duration = Duration::from_secs(2);
/// agent の登録の期限
const AGENT_TIMEOUT: Duration = Duration::from_secs(25);

/// この host の Bluetooth。
#[derive(Default)]
pub struct SystemBluetooth {
    /// agent を登録した D-Bus の接続。閉じると登録が解けるので、process の間持つ
    agent_bus: OnceLock<Bus>,
}

impl Bluetooth for SystemBluetooth {
    fn objects(&self) -> Result<BluezObjects, AdapterUnavailableError> {
        // 呼び出しごとに接続する。bluetoothd が起動し直した後も、前の接続の状態に左右されない
        Bus::system(QUERY_TIMEOUT)
            .and_then(|bus| bus.objects())
            .map_err(|error| AdapterUnavailableError(error.to_string()))
    }

    fn register_agent(&self) -> Result<(), AdapterUnavailableError> {
        let bus = Bus::system(AGENT_TIMEOUT).map_err(|error| AdapterUnavailableError(error.to_string()))?;
        bus.register_agent()
            .map_err(|error| AdapterUnavailableError(error.to_string()))?;
        self.agent_bus
            .set(bus)
            .map_err(|_| AdapterUnavailableError("the agent is already registered".to_owned()))
    }

    fn disconnect(&self, adapter_index: u16, address: Address) -> Result<(), AdapterUnavailableError> {
        mgmt::disconnect(adapter_index, address)
    }

    fn load_link_key(
        &self,
        adapter_index: u16,
        address: Address,
        key: &LinkKey,
    ) -> Result<(), AdapterUnavailableError> {
        mgmt::load_link_key(adapter_index, address, key)
    }

    fn link_key_events(&self) -> io::Result<Box<dyn LinkKeyEvents>> {
        Ok(Box::new(mgmt::ManagementEvents::open()?))
    }

    fn check_adapter_reset(&self, adapter: &Adapter) -> Result<(), AdapterUnavailableError> {
        usb::check_adapter_reset(adapter.index())
    }

    fn reset_adapter(&self, adapter: &Adapter) -> Result<(), AdapterUnavailableError> {
        usb::reset_adapter(adapter.index())
    }

    fn start_session(&self, adapter: &Adapter, target: SessionTarget) -> io::Result<Box<dyn Session>> {
        Ok(Box::new(session::SystemSession::start(adapter.clone(), target)?))
    }
}
