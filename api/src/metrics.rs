//! /api/metrics が返す Prometheus のメトリクス: 接続の状態と、再接続の試行・アダプタのリセット・controller の失敗の回数。
//!
//! 回数は process の中で数え、API が起動し直すと 0 に戻る (Prometheus の counter の reset として扱われる)。

use std::fmt::Write as _;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::controller::{ConnectionMode, ConnectionState};

/// Prometheus の text format (0.0.4)。
pub(crate) const CONTENT_TYPE: &str = "text/plain; version=0.0.4; charset=utf-8";

/// こちらから Switch へ再接続した 1 回の試行の結果。
#[derive(Clone, Copy)]
pub(crate) enum ReconnectResult {
    /// Switch が player 番号を決めた (state が connected になった)
    Connected,
    /// Switch が接続を受けた後、player 番号を決める前に切れた。間隔を延ばさずに試し直す
    Dropped,
    /// Switch が接続を受けなかった (断った・応答しなかった)。続くと試行の間隔を延ばす
    NotAccepted,
    /// controller が失敗で止まった (crashed)
    Crashed,
    /// 結果が出る前に API が試行を止めた (時間切れ、/api/disconnect 等の操作、アダプタのリセット、API の終了)
    Stopped,
}

impl ReconnectResult {
    const ALL: [Self; 5] = [
        Self::Connected,
        Self::Dropped,
        Self::NotAccepted,
        Self::Crashed,
        Self::Stopped,
    ];

    fn as_str(self) -> &'static str {
        match self {
            Self::Connected => "connected",
            Self::Dropped => "dropped",
            Self::NotAccepted => "not_accepted",
            Self::Crashed => "crashed",
            Self::Stopped => "stopped",
        }
    }
}

static RECONNECT_ATTEMPTS: [AtomicU64; ReconnectResult::ALL.len()] =
    [const { AtomicU64::new(0) }; ReconnectResult::ALL.len()];
static ADAPTER_RESETS: AtomicU64 = AtomicU64::new(0);
static CRASHES: AtomicU64 = AtomicU64::new(0);

pub(crate) fn count_reconnect_attempt(result: ReconnectResult) {
    RECONNECT_ATTEMPTS[result as usize].fetch_add(1, Ordering::Relaxed);
}

pub(crate) fn count_adapter_reset() {
    ADAPTER_RESETS.fetch_add(1, Ordering::Relaxed);
}

pub(crate) fn count_crash() {
    CRASHES.fetch_add(1, Ordering::Relaxed);
}

/// 今の接続の `state` と `mode` と、数えた回数を text format にする。label の値は、今は起きていない値と 0 回のものも出す
/// (series が途中から現れると、rate と increase が最初の増加を数えない)。
pub(crate) fn render(state: ConnectionState, mode: ConnectionMode) -> String {
    let mut text = String::new();
    write_family(
        &mut text,
        "switch2_controller_state",
        "gauge",
        "接続の状態 (/api/status の state)。今の状態の series だけが 1",
    );
    for value in ConnectionState::ALL {
        let sample = u8::from(value == state);
        let _ = writeln!(
            text,
            "switch2_controller_state{{state=\"{}\"}} {sample}",
            value.as_str()
        );
    }
    write_family(
        &mut text,
        "switch2_controller_mode",
        "gauge",
        "API が保とうとする接続 (/api/status の mode)。今の mode の series だけが 1",
    );
    for value in ConnectionMode::ALL {
        let sample = u8::from(value == mode);
        let _ = writeln!(text, "switch2_controller_mode{{mode=\"{}\"}} {sample}", value.as_str());
    }
    write_family(
        &mut text,
        "switch2_controller_reconnect_attempts_total",
        "counter",
        "こちらから Switch へ再接続した試行の数 (結果ごと)",
    );
    for result in ReconnectResult::ALL {
        let _ = writeln!(
            text,
            "switch2_controller_reconnect_attempts_total{{result=\"{}\"}} {}",
            result.as_str(),
            RECONNECT_ATTEMPTS[result as usize].load(Ordering::Relaxed)
        );
    }
    write_family(
        &mut text,
        "switch2_controller_adapter_resets_total",
        "counter",
        "Switch とつながらないので Bluetooth アダプタを USB でリセットしようとした数 (リセットに失敗しても数える)",
    );
    let _ = writeln!(
        text,
        "switch2_controller_adapter_resets_total {}",
        ADAPTER_RESETS.load(Ordering::Relaxed)
    );
    write_family(
        &mut text,
        "switch2_controller_crashes_total",
        "counter",
        "controller が失敗で止まった (state が crashed になった) 数",
    );
    let _ = writeln!(
        text,
        "switch2_controller_crashes_total {}",
        CRASHES.load(Ordering::Relaxed)
    );
    text
}

fn write_family(text: &mut String, name: &str, kind: &str, help: &str) {
    let _ = writeln!(text, "# HELP {name} {help}\n# TYPE {name} {kind}");
}
