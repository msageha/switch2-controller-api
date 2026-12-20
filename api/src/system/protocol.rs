//! Pro Controller の HID の report: Switch の subcommand への応答と、入力の report。
//!
//! 応答の値は、Pro Controller の report を Switch に受け付けさせてきた nuxbt の実装に合わせる。違う値にした箇所は、その
//! 箇所に理由を書く。

use std::time::Instant;

use rand::seq::IndexedRandom;

use crate::bluetooth::Address;

/// report の長さ
pub const REPORT_SIZE: usize = 50;

/// Switch の subcommand の応答に入れる振動の byte の候補。応答のたびに選び直す (本物の Pro Controller も変わる)
const VIBRATOR_BYTES: [u8; 4] = [0xA0, 0xB0, 0xC0, 0x90];
/// Pro Controller の id (device info の応答)
const CONTROLLER_ID: u8 = 0x03;
/// battery が満ちた状態 (上位 4 bit) と、Pro Controller の接続の情報 (下位 4 bit)
const BATTERY_AND_CONNECTION: u8 = 0x90;
const BODY_COLOR: [u8; 3] = [0x82; 3];
const BUTTONS_COLOR: [u8; 3] = [0x0F; 3];
/// スティックの parameter (dead zone 等)。左右で同じ値を使う
const STICK_PARAMETERS: [u8; 18] = [
    0x0F, 0x30, 0x61, 0x96, 0x30, 0xF3, 0xD4, 0x14, 0x54, 0x41, 0x15, 0x54, 0xC7, 0x79, 0x9C, 0x33, 0x36, 0x63,
];
/// スティックの工場の較正値 (SPI 0x603D で返す)。Switch はスティックの値をこれで正規化する
pub const LEFT_STICK_CALIBRATION: StickCalibration = StickCalibration {
    center: (2159, 1916),
    below: (1517, 1465),
    above: (1466, 1583),
};
pub const RIGHT_STICK_CALIBRATION: StickCalibration = StickCalibration {
    center: (2070, 2013),
    below: (1522, 1531),
    above: (1414, 1510),
};
/// 6 軸センサーの工場の較正値 (SPI 0x6020)
const SIX_AXIS_CALIBRATION: [u8; 24] = [
    0xD3, 0xFF, 0xD5, 0xFF, 0x55, 0x01, 0x00, 0x40, 0x00, 0x40, 0x00, 0x40, 0x19, 0x00, 0xDD, 0xFF, 0xDC, 0xFF, 0x3B,
    0x34, 0x3B, 0x34, 0x3B, 0x34,
];
/// 6 軸センサーを有効にされたときに返す、静止した値
const IMU_DATA: [u8; 36] = [
    0x75, 0xFD, 0xFD, 0xFF, 0x09, 0x10, 0x21, 0x00, 0xD5, 0xFF, 0xE0, 0xFF, 0x72, 0xFD, 0xF9, 0xFF, 0x0A, 0x10, 0x22,
    0x00, 0xD5, 0xFF, 0xE0, 0xFF, 0x76, 0xFD, 0xFC, 0xFF, 0x09, 0x10, 0x23, 0x00, 0xD5, 0xFF, 0xE0, 0xFF,
];

/// スティックの較正値。値は 12 bit の (x, y)
pub struct StickCalibration {
    pub center: (u16, u16),
    /// 中心から左・下への幅
    pub below: (u16, u16),
    /// 中心から右・上への幅
    pub above: (u16, u16),
}

/// 入力の report に入れるボタンとスティック (report の 4〜12 byte)。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ControllerInput {
    pub buttons: [u8; 3],
    /// スティックの 12 bit の (x, y)。None なら report のスティックの値を変えない (device info を問い合わせられた後は中心)
    pub left_stick: Option<(u16, u16)>,
    pub right_stick: Option<(u16, u16)>,
}

/// Switch との 1 回の接続の、Pro Controller としての状態。
pub struct Protocol {
    adapter_address: Address,
    report: [u8; REPORT_SIZE],
    /// Switch が device info を問い合わせた。問い合わせるまでは、ボタンとスティックを report に入れない
    device_info_queried: bool,
    timer: u8,
    timestamp: Option<Instant>,
    vibrator_report: u8,
    imu_enabled: bool,
    pub vibration_enabled: bool,
    /// Switch が player の LED で割り当てた番号
    pub player: Option<u8>,
}

impl Protocol {
    /// `adapter_address` は、device info の応答に入れるこちらのアダプタの address。
    pub fn new(adapter_address: Address) -> Self {
        let mut protocol = Self {
            adapter_address,
            report: [0; REPORT_SIZE],
            device_info_queried: false,
            timer: 0,
            timestamp: None,
            vibrator_report: random_vibrator_byte(),
            imu_enabled: false,
            vibration_enabled: false,
            player: None,
        };
        protocol.set_empty_report();
        protocol
    }

    /// 次に送る report を返し、report を空に戻す。
    pub fn take_report(&mut self) -> [u8; REPORT_SIZE] {
        let report = self.report;
        self.set_empty_report();
        report
    }

    /// Switch から受け取った report (`None` なら何も受け取っていない) に応える report を組む。
    pub fn process(&mut self, data: Option<&[u8]>) {
        // 50 byte に満たない report、output report (0xA2) でない report、知らない subcommand には応えず、入力の report を
        // 返す。拒否 (NACK) を返すと Switch と送り合いが続く
        let Some(data) = data.filter(|data| data.len() >= REPORT_SIZE && data[0] == 0xA2) else {
            self.set_full_input_report();
            return;
        };
        let subcommand = &data[11..];
        match subcommand[0] {
            0x02 => {
                self.device_info_queried = true;
                self.set_subcommand_reply();
                self.set_device_info();
            }
            0x08 => {
                self.set_subcommand_reply();
                self.set_ack(0x80, 0x08);
            }
            0x10 => {
                self.set_subcommand_reply();
                self.spi_read(subcommand);
            }
            0x03 => {
                self.set_subcommand_reply();
                self.set_ack(0x80, 0x03);
            }
            0x04 => {
                self.set_subcommand_reply();
                self.set_ack(0x83, 0x04);
            }
            0x40 => {
                self.set_subcommand_reply();
                self.imu_enabled = subcommand[1] == 0x01;
                self.set_ack(0x80, 0x40);
            }
            0x48 => {
                self.set_subcommand_reply();
                // 本物の controller と同じく、data の無い ACK (0x80) で応える。0x82 は data 付きの ACK を表す
                self.set_ack(0x80, 0x48);
                self.vibration_enabled = true;
            }
            0x30 => {
                self.set_subcommand_reply();
                self.set_ack(0x80, 0x30);
                self.player = match subcommand[1] {
                    0x01 | 0x10 => Some(1),
                    0x03 | 0x30 => Some(2),
                    0x07 | 0x70 => Some(3),
                    0x0F | 0xF0 => Some(4),
                    _ => self.player,
                };
            }
            0x22 => {
                self.set_subcommand_reply();
                self.set_ack(0x80, 0x22);
            }
            0x21 => {
                self.set_subcommand_reply();
                self.set_ack(0xA0, 0x21);
                self.report[16..24].copy_from_slice(&[0x01, 0x00, 0xFF, 0x00, 0x08, 0x00, 0x1B, 0x01]);
                self.report[49] = 0xC8;
            }
            _ => self.set_full_input_report(),
        }
    }

    /// 送れなかった subcommand の応答 `report` を、次に送る report に戻す。入力の部分 (timer・ボタン・スティック) は、この
    /// 周期のものに組み直す。
    pub fn restore_reply(&mut self, report: [u8; REPORT_SIZE]) {
        self.report = report;
        self.set_standard_input_report();
    }

    /// report のボタンとスティックを `input` にする。スティックを指定しなければ、中心のまま。
    pub fn set_input(&mut self, input: &ControllerInput) {
        self.report[4..7].copy_from_slice(&input.buttons);
        if let Some(left) = input.left_stick {
            self.report[7..10].copy_from_slice(&pack_stick(left));
        }
        if let Some(right) = input.right_stick {
            self.report[10..13].copy_from_slice(&pack_stick(right));
        }
    }

    fn set_empty_report(&mut self) {
        self.report = [0; REPORT_SIZE];
        self.report[0] = 0xA1;
    }

    fn set_subcommand_reply(&mut self) {
        self.report[1] = 0x21;
        self.vibrator_report = random_vibrator_byte();
        self.set_standard_input_report();
    }

    fn set_full_input_report(&mut self) {
        self.report[1] = 0x30;
        self.set_standard_input_report();
        if self.imu_enabled {
            self.report[14..].copy_from_slice(&IMU_DATA);
        }
    }

    fn set_standard_input_report(&mut self) {
        self.set_timer();
        if self.device_info_queried {
            self.report[3] = BATTERY_AND_CONNECTION;
            self.report[4..7].fill(0);
            self.report[7..10].copy_from_slice(&pack_stick(LEFT_STICK_CALIBRATION.center));
            self.report[10..13].copy_from_slice(&pack_stick(RIGHT_STICK_CALIBRATION.center));
            self.report[13] = self.vibrator_report;
        }
    }

    /// report の timer の byte を、前の report からの経過時間だけ進める (1 ms に 4 つ、255 で一周する)。
    fn set_timer(&mut self) {
        let now = Instant::now();
        let Some(timestamp) = self.timestamp.replace(now) else {
            self.report[2] = 0;
            return;
        };
        let elapsed_ticks = now.duration_since(timestamp).as_micros() * 4 / 1000;
        #[expect(clippy::cast_possible_truncation)]
        let ticks = (elapsed_ticks % 256) as u8;
        self.timer = self.timer.wrapping_add(ticks);
        self.report[2] = self.timer;
    }

    fn set_ack(&mut self, ack: u8, subcommand: u8) {
        self.report[14] = ack;
        self.report[15] = subcommand;
    }

    fn set_device_info(&mut self) {
        self.set_ack(0x82, 0x02);
        // firmware の版
        self.report[16] = 0x03;
        self.report[17] = 0x8B;
        self.report[18] = CONTROLLER_ID;
        self.report[19] = 0x02;
        self.report[20..26].copy_from_slice(&self.adapter_address.octets());
        self.report[26] = 0x01;
        // 色を SPI から読ませる
        self.report[27] = 0x01;
    }

    fn spi_read(&mut self, subcommand: &[u8]) {
        let address_low = subcommand[1];
        let address_high = subcommand[2];
        self.set_ack(0x90, 0x10);
        self.report[16] = address_low;
        self.report[17] = address_high;
        self.report[20] = subcommand[5];
        match (address_high, address_low) {
            // serial number: Switch は 0xFF を番号なしとして扱う
            (0x60, 0x00) => self.report[21..37].fill(0xFF),
            // 本体とボタンの色、grip の色 (無し)
            (0x60, 0x50) => {
                self.report[21..24].copy_from_slice(&BODY_COLOR);
                self.report[24..27].copy_from_slice(&BUTTONS_COLOR);
                self.report[27..34].fill(0xFF);
            }
            // 6 軸センサーとスティックの工場の parameter
            (0x60, 0x80) => {
                self.report[21..27].copy_from_slice(&[0x50, 0xFD, 0x00, 0x00, 0xC6, 0x0F]);
                self.report[27..45].copy_from_slice(&STICK_PARAMETERS);
            }
            // スティックの parameter の 2 組目。本物も 1 組目と同じ値を持つ
            (0x60, 0x98) => self.report[21..39].copy_from_slice(&STICK_PARAMETERS),
            // 利用者の較正値 (無し)
            (0x80, 0x10) => self.report[21..45].fill(0xFF),
            // スティックの工場の較正値と色
            (0x60, 0x3D) => {
                // 左は右・上への幅・中心・左・下への幅、右は中心・左・下への幅・右・上への幅の順に並べる
                let (left, right) = (&LEFT_STICK_CALIBRATION, &RIGHT_STICK_CALIBRATION);
                let values = [
                    left.above,
                    left.center,
                    left.below,
                    right.center,
                    right.below,
                    right.above,
                ];
                for (bytes, value) in self.report[21..39].as_chunks_mut::<3>().0.iter_mut().zip(values) {
                    bytes.copy_from_slice(&pack_stick(value));
                }
                self.report[39] = 0xFF;
                self.report[40..43].copy_from_slice(&BODY_COLOR);
                self.report[43..46].copy_from_slice(&BUTTONS_COLOR);
            }
            (0x60, 0x20) => self.report[21..45].copy_from_slice(&SIX_AXIS_CALIBRATION),
            _ => {}
        }
    }
}

/// `report` が Switch の subcommand への応答か。
pub fn is_subcommand_reply(report: &[u8; REPORT_SIZE]) -> bool {
    report[1] == 0x21
}

/// 12 bit の (x, y) を、report と SPI の 3 byte (x と y を little endian で詰めたもの) にする。
fn pack_stick((x, y): (u16, u16)) -> [u8; 3] {
    let [x_low, x_high] = x.to_le_bytes();
    let [y_low, y_high] = y.to_le_bytes();
    [x_low, (y_low << 4) | (x_high & 0x0F), (y_high << 4) | (y_low >> 4)]
}

fn random_vibrator_byte() -> u8 {
    *VIBRATOR_BYTES
        .choose(&mut rand::rng())
        .expect("the candidates are not empty")
}
