//! USB のアダプタのリセット。
//!
//! アダプタは、kernel にも bluetoothd にも誤りを出さないまま Switch と接続できなくなることがあり、bluetoothd の起動し直しでは
//! 直らない。USB のリセットで kernel がアダプタを接続し直すと、driver が firmware を読み込み直して直る。

use std::fs::{self, File, OpenOptions};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};

use crate::errors::AdapterUnavailableError;

/// USBDEVFS_RESET: _IO('U', 20) (Linux の include/uapi/linux/usbdevice_fs.h)
const USBDEVFS_RESET: libc::Ioctl = 0x5514;

/// kernel の `adapter_index` (hciN の N) のアダプタを、[`reset_adapter`] でリセットできるかを、リセットせずに確かめる。
pub fn check_adapter_reset(adapter_index: u16) -> Result<(), AdapterUnavailableError> {
    open_device(adapter_index).map(drop)
}

/// kernel の `adapter_index` (hciN の N) のアダプタを USB でリセットする。
pub fn reset_adapter(adapter_index: u16) -> Result<(), AdapterUnavailableError> {
    let (device, node) = open_device(adapter_index)?;
    // SAFETY: USBDEVFS_RESET は引数を取らず、開いた device node の fd に対して呼ぶ
    if unsafe { libc::ioctl(device.as_raw_fd(), USBDEVFS_RESET) } < 0 {
        return Err(reset_error(&node, &std::io::Error::last_os_error()));
    }
    Ok(())
}

/// hciN の USB の機器の device node (`/dev/bus/usb/<bus>/<device>`) を、リセットに要る書き込みで開く。書き込みは deploy の
/// udev rule が service の group に許す。
fn open_device(adapter_index: u16) -> Result<(File, PathBuf), AdapterUnavailableError> {
    let node = device_node(adapter_index)?;
    let device = OpenOptions::new()
        .write(true)
        .open(&node)
        .map_err(|error| reset_error(&node, &error))?;
    Ok((device, node))
}

fn reset_error(node: &Path, error: &std::io::Error) -> AdapterUnavailableError {
    AdapterUnavailableError(format!(
        "cannot reset the Bluetooth adapter at {}: {error}",
        node.display()
    ))
}

/// hciN の USB の機器の device node。hciN の device は USB の interface なので、その親の機器の bus と device の番号から
/// 決める。
fn device_node(adapter_index: u16) -> Result<PathBuf, AdapterUnavailableError> {
    let interface = Path::new("/sys/class/bluetooth")
        .join(format!("hci{adapter_index}"))
        .join("device");
    let interface = fs::canonicalize(&interface).map_err(|error| {
        AdapterUnavailableError(format!(
            "cannot reset the Bluetooth adapter hci{adapter_index}: cannot find its device: {error}"
        ))
    })?;
    let device = interface.parent().unwrap_or(&interface);
    let read_number = |name: &str| {
        fs::read_to_string(device.join(name))
            .ok()
            .and_then(|text| text.trim().parse::<u16>().ok())
            .ok_or_else(|| {
                AdapterUnavailableError(format!(
                    "cannot reset the Bluetooth adapter hci{adapter_index}: it is not a USB adapter"
                ))
            })
    };
    let bus = read_number("busnum")?;
    let number = read_number("devnum")?;
    Ok(PathBuf::from(format!("/dev/bus/usb/{bus:03}/{number:03}")))
}
