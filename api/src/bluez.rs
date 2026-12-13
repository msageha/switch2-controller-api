//! BlueZ (bluetoothd) が知っている、アダプタと Switch の Bluetooth の状態。

use serde::Serialize;
use tracing::warn;
use utoipa::ToSchema;

use crate::bluetooth::{Adapter, Address, Bluetooth};
use crate::errors::AdapterUnavailableError;

/// BlueZ から読んだ、アダプタと再接続の対象の状態。
#[derive(Clone, Debug, Serialize, ToSchema)]
#[schema(as = BluetoothStatusResponse)]
pub struct BluetoothStatus {
    /// 使っているアダプタの address。controller が無いとき (作る前と /api/disconnect の後) は null
    #[schema(value_type = Option<String>, required = true)]
    pub adapter_address: Option<Address>,
    /// BlueZ が再接続の対象とペアリングしているか。対象が無いときは null
    #[schema(required = true)]
    pub switch_paired: Option<bool>,
    /// 再接続の対象の link key を、この API か BlueZ が保存しているか。true なら、切断の後に同じ Switch への再接続 (最大 2 回) が
    /// 失敗しても、こちらから再接続を試し続ける (失敗した直後は 10 秒の間隔から始め、続けて失敗するたびに倍にして
    /// RETRY_INTERVAL まで延ばし、接続するか /api/reconnect を受けると 10 秒から数え直す)。false なら Switch からの接続を
    /// 待ち受ける。Switch 2 はペアリングで No Bonding を指定するので BlueZ は link key を保存しないが、この API はペアリングで
    /// 決まった key を保存する。対象が無いときは null
    #[schema(required = true)]
    pub switch_bonded: Option<bool>,
    /// 再接続の対象と Bluetooth でつながっているか。対象が無いときは null
    #[schema(required = true)]
    pub switch_connected: Option<bool>,
}

/// API が使うアダプタ。アダプタが複数あれば、path の順で最初のもの。
///
/// # Errors
///
/// bluetoothd に問い合わせられないか、アダプタが無い。
pub fn find_adapter(bluetooth: &dyn Bluetooth) -> Result<Adapter, AdapterUnavailableError> {
    let objects = bluetooth
        .objects()
        .map_err(|error| AdapterUnavailableError(format!("cannot read BlueZ adapters: {error}")))?;
    objects
        .adapters
        .into_iter()
        .min()
        .ok_or_else(|| AdapterUnavailableError("no Bluetooth adapter is available".to_owned()))
}

/// `address` の link key を BlueZ が保存しているか。
///
/// # Errors
///
/// bluetoothd に問い合わせられない。
pub fn is_bonded(bluetooth: &dyn Bluetooth, address: Address) -> Result<bool, AdapterUnavailableError> {
    let objects = bluetooth
        .objects()
        .map_err(|error| AdapterUnavailableError(format!("cannot read BlueZ devices: {error}")))?;
    Ok(objects
        .devices
        .iter()
        .any(|device| device.address == address && device.bonded))
}

/// `adapter_path` のアダプタと `switch_address` の Switch の状態。bluetoothd に問い合わせられなければ None。
pub fn bluetooth_status(
    bluetooth: &dyn Bluetooth,
    adapter_path: Option<&str>,
    switch_address: Option<Address>,
) -> Option<BluetoothStatus> {
    let objects = match bluetooth.objects() {
        Ok(objects) => objects,
        Err(error) => {
            warn!("cannot read BlueZ objects: {error}");
            return None;
        }
    };
    let adapter_address = adapter_path.and_then(|path| {
        objects
            .adapters
            .iter()
            .find(|adapter| adapter.path == path)
            .map(|adapter| adapter.address)
    });
    // BlueZ は link key の無い device を切断の後に消すので、見つからなければ 3 つとも false にする
    let device = switch_address.map(|address| objects.devices.iter().find(|device| device.address == address));
    Some(BluetoothStatus {
        adapter_address,
        switch_paired: device.map(|device| device.is_some_and(|device| device.paired)),
        switch_bonded: device.map(|device| device.is_some_and(|device| device.bonded)),
        switch_connected: device.map(|device| device.is_some_and(|device| device.connected)),
    })
}
