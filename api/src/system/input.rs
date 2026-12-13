//! session が周期ごとに進める入力の列。macro を積んだ順に、展開した行を書いた秒数ずつ report に入れる。

use std::collections::VecDeque;
use std::time::Instant;

use crate::input_macro::{Button, Input, Inputs, Macro, Step, Stick};
use crate::system::protocol::{ControllerInput, LEFT_STICK_CALIBRATION, RIGHT_STICK_CALIBRATION, StickCalibration};

/// 実行している行。
struct RunningStep {
    input: ControllerInput,
    /// 入力を押している (送り続ける)
    active: bool,
    seconds: f64,
    /// 始めた時刻。None なら、最初の周期で終える
    started_at: Option<Instant>,
}

/// 積んだ macro を順に実行する。
#[derive(Default)]
pub struct InputQueue {
    waiting: VecDeque<(String, Macro)>,
    /// 実行している macro の ID と、その残りの行
    current: Option<(String, VecDeque<Step>)>,
    step: Option<RunningStep>,
    /// 最後に実行し終えた macro の ID。完了は macro ごとに 1 回だけ知らせる
    reported_finished: Option<String>,
}

impl InputQueue {
    pub fn push(&mut self, id: String, input: Macro) {
        self.waiting.push_back((id, input));
    }

    /// 実行中と待ち行列の入力を捨て、離した状態で待つ macro を `id` で積む。
    ///
    /// 待ち受けに戻って接続し直したときに押す L+R は、Switch が入力を受け付けるのに要るので捨てない。
    pub fn clear(&mut self, id: String) {
        let reconnect_input = if self.current.is_none() { self.step.take() } else { None };
        self.discard();
        self.step = reconnect_input;
        // 次の周期で始める入力が、押していた入力を離した状態を挟まずに送られないよう、離して待つ macro を先に積む
        self.push(id, Macro::release());
    }

    /// 実行中と待ち行列の入力を捨てる。
    pub fn discard(&mut self) {
        self.waiting.clear();
        self.current = None;
        self.step = None;
    }

    /// 待ち受けに戻って接続し直した Switch は、L と R を押すまで入力を受け付けないので、最初の周期で押す。
    pub fn press_l_and_r(&mut self) {
        let inputs = Inputs::from_iter([Input::Button(Button::L), Input::Button(Button::R)]);
        self.step = Some(RunningStep {
            input: controller_input(&inputs),
            active: true,
            seconds: 0.0,
            started_at: None,
        });
    }

    /// 入力を押しているか。押している間は、report が前と同じでも毎周期送る (Bluetooth の packet を 1 つ失っても入力が
    /// 途切れないように)。
    pub fn is_active(&self) -> bool {
        self.step.as_ref().is_some_and(|step| step.active)
    }

    /// この周期の report に入れる入力。実行している行が無ければ、次の行を始める。
    pub fn start_cycle(&mut self) -> Option<ControllerInput> {
        if self.step.is_none() {
            // 実行している macro が終わってから次の macro を始める
            if self.current.as_ref().is_none_or(|(_, steps)| steps.is_empty())
                && let Some((id, input)) = self.waiting.pop_front()
            {
                self.current = Some((id, input.steps().into()));
            }
            if let Some((_, steps)) = &mut self.current
                && let Some(step) = steps.pop_front()
            {
                self.step = Some(RunningStep {
                    input: controller_input(&step.inputs),
                    active: !step.inputs.is_empty(),
                    seconds: step.seconds,
                    // macro の展開に時間がかかっても行の秒数を削らないよう、展開した後から数える
                    started_at: Some(Instant::now()),
                });
            }
        }
        self.step.as_ref().filter(|step| step.active).map(|step| step.input)
    }

    /// [`Self::start_cycle`] の入力を Switch へ送った後に呼び、書いた秒数を過ぎた行を終える。この周期で実行し終えた macro が
    /// あれば、その ID を返す。
    pub fn finish_cycle(&mut self) -> Option<String> {
        let step = self.step.as_ref()?;
        let elapsed = step
            .started_at
            .map_or(f64::INFINITY, |started_at| started_at.elapsed().as_secs_f64());
        // 0 秒の行は、時計の分解能によらず始めた周期で終える
        if step.seconds == 0.0 || elapsed > step.seconds {
            self.step = None;
        }
        // 実行し終えた macro の ID は、次の macro を始めるか捨てるまで残る
        let finished = match &self.current {
            Some((id, steps)) if steps.is_empty() && self.step.is_none() => Some(id),
            _ => None,
        };
        if let Some(id) = finished
            && self.reported_finished.as_ref() != Some(id)
        {
            self.reported_finished = Some(id.clone());
            return Some(id.clone());
        }
        None
    }
}

fn controller_input(inputs: &Inputs) -> ControllerInput {
    let mut input = ControllerInput::default();
    for item in inputs.iter() {
        match *item {
            Input::Button(button) => {
                let (byte, bit) = button_bit(button);
                input.buttons[byte] |= 1 << bit;
            }
            Input::Stick {
                stick: Stick::Left,
                x,
                y,
            } => {
                input.left_stick = Some(stick_position(x, y, &LEFT_STICK_CALIBRATION));
            }
            Input::Stick {
                stick: Stick::Right,
                x,
                y,
            } => {
                input.right_stick = Some(stick_position(x, y, &RIGHT_STICK_CALIBRATION));
            }
        }
    }
    input
}

/// report のボタンの 3 byte (右側・共通・左側) のうち、`button` の byte と bit。
fn button_bit(button: Button) -> (usize, u8) {
    match button {
        Button::Y => (0, 0),
        Button::X => (0, 1),
        Button::B => (0, 2),
        Button::A => (0, 3),
        Button::R => (0, 6),
        Button::Zr => (0, 7),
        Button::Minus => (1, 0),
        Button::Plus => (1, 1),
        Button::R3 => (1, 2),
        Button::L3 => (1, 3),
        Button::Home => (1, 4),
        Button::Capture => (1, 5),
        Button::Down => (2, 0),
        Button::Up => (2, 1),
        Button::Right => (2, 2),
        Button::Left => (2, 3),
        Button::L => (2, 6),
        Button::Zl => (2, 7),
    }
}

/// (x, y) (-100〜100、右・上が正) を、`calibration` で Switch が正規化したときに同じ割合になる 12 bit の値にする。
fn stick_position(x: i8, y: i8, calibration: &StickCalibration) -> (u16, u16) {
    let scale = |ratio: i8, center: u16, below: u16, above: u16| -> u16 {
        let ratio = f64::from(ratio) / 100.0;
        let width = if ratio < 0.0 { below } else { above };
        // 値は 0〜4095 に収まる
        #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let position = (f64::from(center) + ratio * f64::from(width)).round_ties_even() as u16;
        position
    };
    let (center, below, above) = (calibration.center, calibration.below, calibration.above);
    (
        scale(x, center.0, below.0, above.0),
        scale(y, center.1, below.1, above.1),
    )
}
