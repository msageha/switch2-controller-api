//! BlueZ (bluetoothd) との D-Bus の呼び出し。
//!
//! zbus の API は async なので、呼び出しごとに [`zbus::block_on`] で完了を待つ。この process では tokio の task の外
//! (session の thread と、tokio の blocking thread) からだけ呼ぶ。

use std::collections::HashMap;
use std::future::poll_fn;
use std::pin::pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Poll, Waker};
use std::thread;
use std::time::Duration;

use zbus::{Connection, ObjectPath, OwnedObjectPath, OwnedVariant, Variant};

use agent::Agent;

use crate::bluetooth::{Adapter, BluezObjects, Device};

const SERVICE: &str = "org.bluez";
const ADAPTER_INTERFACE: &str = "org.bluez.Adapter1";
const DEVICE_INTERFACE: &str = "org.bluez.Device1";
const AGENT_PATH: &str = "/switch2_controller_api/agent";

type ManagedObjects = HashMap<OwnedObjectPath, HashMap<String, HashMap<String, OwnedVariant>>>;

/// bluetoothd への D-Bus の接続。呼び出しは `timeout` で打ち切る。
pub struct Bus(Connection);

impl Bus {
    /// 接続と認証も `timeout` で打ち切る。
    ///
    /// # Errors
    ///
    /// system bus に接続できないか、`timeout` までに接続を終えられない。
    pub fn system(timeout: Duration) -> zbus::Result<Self> {
        let connecting = zbus::connection::Builder::system().method_timeout(timeout).build();
        block_on_within(timeout, connecting)?
            .unwrap_or_else(|| {
                Err(zbus::Error::Failure(format!(
                    "the system bus did not finish the connection within {}s",
                    timeout.as_secs()
                )))
            })
            .map(Self)
    }

    fn call<B>(&self, path: &str, interface: &str, method: &str, body: &B) -> zbus::Result<zbus::Message>
    where
        B: serde::Serialize + zbus::DynamicType,
    {
        zbus::block_on(self.0.call_method(Some(SERVICE), path, Some(interface), method, body))
    }

    fn managed_objects(&self) -> zbus::Result<ManagedObjects> {
        // proxy は作らない。proxy は introspection を求めるので、読まれない応答が残りうる
        self.call("/", "org.freedesktop.DBus.ObjectManager", "GetManagedObjects", &())?
            .body()
            .deserialize()
    }

    /// BlueZ が出しているアダプタと機器。
    pub fn objects(&self) -> zbus::Result<BluezObjects> {
        let mut objects = BluezObjects::default();
        for (path, interfaces) in self.managed_objects()? {
            if let Some(adapter) = interfaces.get(ADAPTER_INTERFACE)
                && let Some(address) = string_property(adapter, "Address").and_then(|address| address.parse().ok())
            {
                objects.adapters.push(Adapter {
                    path: path.as_str().to_owned(),
                    address,
                });
            }
            if let Some(device) = interfaces.get(DEVICE_INTERFACE)
                && let Some(address) = string_property(device, "Address").and_then(|address| address.parse().ok())
            {
                objects.devices.push(Device {
                    address,
                    paired: bool_property(device, "Paired"),
                    bonded: bool_property(device, "Bonded"),
                    connected: bool_property(device, "Connected"),
                });
            }
        }
        Ok(objects)
    }

    /// 接続している機器の D-Bus の path。
    pub fn connected_device_paths(&self) -> zbus::Result<Vec<String>> {
        Ok(self
            .managed_objects()?
            .into_iter()
            .filter(|(_, interfaces)| {
                interfaces
                    .get(DEVICE_INTERFACE)
                    .is_some_and(|device| bool_property(device, "Connected"))
            })
            .map(|(path, _)| path.as_str().to_owned())
            .collect())
    }

    pub fn set_adapter_property(&self, adapter: &Adapter, name: &str, value: Variant<'_>) -> zbus::Result<()> {
        self.call(
            &adapter.path,
            "org.freedesktop.DBus.Properties",
            "Set",
            &(ADAPTER_INTERFACE, name, value),
        )?;
        Ok(())
    }

    pub fn remove_device(&self, adapter: &Adapter, device_path: &str) -> zbus::Result<()> {
        self.call(
            &adapter.path,
            ADAPTER_INTERFACE,
            "RemoveDevice",
            &(ObjectPath::try_from(device_path)?,),
        )?;
        Ok(())
    }

    /// SDP の record を BlueZ に登録する。登録はこの接続が閉じるまで続く。
    pub fn register_profile(&self, path: &str, uuid: &str, options: HashMap<&str, Variant<'_>>) -> zbus::Result<()> {
        self.call(
            "/org/bluez",
            "org.bluez.ProfileManager1",
            "RegisterProfile",
            &(ObjectPath::try_from(path)?, uuid, options),
        )?;
        Ok(())
    }

    /// ペアリングを確認の手順なしで承認する agent を、既定の agent として BlueZ に登録する。登録はこの接続が閉じるまで続く。
    pub fn register_agent(&self) -> zbus::Result<()> {
        zbus::block_on(self.0.object_server().at(AGENT_PATH, Agent))?;
        let path = ObjectPath::try_from(AGENT_PATH)?;
        // NoInputNoOutput で登録し、Switch 2 とのペアリングを確認の手順の無い Just Works で済ませる
        self.call(
            "/org/bluez",
            "org.bluez.AgentManager1",
            "RegisterAgent",
            &(&path, "NoInputNoOutput"),
        )?;
        self.call(
            "/org/bluez",
            "org.bluez.AgentManager1",
            "RequestDefaultAgent",
            &(&path,),
        )?;
        Ok(())
    }
}

/// `future` を、最長 `timeout` の間 [`zbus::block_on`] で進める。期限を過ぎたら None。
///
/// # Errors
///
/// 期限を測る thread を作れない。
///
/// zbus の executor は timer を公開しないので、期限は別の thread で測り、過ぎたら future を待つ thread を起こす。
fn block_on_within<F: Future>(timeout: Duration, future: F) -> std::io::Result<Option<F::Output>> {
    #[derive(Default)]
    struct Deadline {
        passed: AtomicBool,
        waker: Mutex<Option<Waker>>,
    }
    let deadline = Arc::new(Deadline::default());
    // future が先に終わったら、送る側を落として timer の thread を終える
    let (_finished, finishing) = mpsc::channel::<()>();
    let timer = Arc::clone(&deadline);
    thread::Builder::new().name("dbus-deadline".to_owned()).spawn(move || {
        if finishing.recv_timeout(timeout) == Err(RecvTimeoutError::Timeout) {
            timer.passed.store(true, Ordering::SeqCst);
            if let Some(waker) = timer.waker.lock().unwrap_or_else(PoisonError::into_inner).take() {
                waker.wake();
            }
        }
    })?;
    let mut future = pin!(future);
    Ok(zbus::block_on(poll_fn(|context| {
        if let Poll::Ready(output) = future.as_mut().poll(context) {
            return Poll::Ready(Some(output));
        }
        // waker を置いてから期限を見る。先に期限を見ると、その間に過ぎた期限の wake を取りこぼす
        *deadline.waker.lock().unwrap_or_else(PoisonError::into_inner) = Some(context.waker().clone());
        if deadline.passed.load(Ordering::SeqCst) {
            Poll::Ready(None)
        } else {
            Poll::Pending
        }
    })))
}

fn string_property(properties: &HashMap<String, OwnedVariant>, name: &str) -> Option<String> {
    properties.get(name).and_then(|value| String::try_from(&**value).ok())
}

fn bool_property(properties: &HashMap<String, OwnedVariant>, name: &str) -> bool {
    properties
        .get(name)
        .and_then(|value| bool::try_from(&**value).ok())
        .unwrap_or(false)
}

/// zbus は interface の method を &self と D-Bus の引数で呼び、この agent は引数を使わない
#[allow(clippy::unused_self, clippy::used_underscore_binding)]
mod agent {
    use zbus::{ObjectPath, interface};

    /// BlueZ の求めるペアリングの確認と承認を、すべて受け入れる agent。
    pub(super) struct Agent;

    #[interface(name = "org.bluez.Agent1")]
    impl Agent {
        fn release(&self) {}

        fn authorize_service(&self, _device: ObjectPath<'_>, _uuid: &str) {}

        fn request_pin_code(&self, _device: ObjectPath<'_>) -> String {
            "0000".to_owned()
        }

        fn request_passkey(&self, _device: ObjectPath<'_>) -> u32 {
            0
        }

        fn display_passkey(&self, _device: ObjectPath<'_>, _passkey: u32, _entered: u16) {}

        fn display_pin_code(&self, _device: ObjectPath<'_>, _pin_code: &str) {}

        fn request_confirmation(&self, _device: ObjectPath<'_>, _passkey: u32) {}

        fn request_authorization(&self, _device: ObjectPath<'_>) {}

        fn cancel(&self) {}
    }
}
