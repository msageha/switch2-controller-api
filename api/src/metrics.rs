//! 接続の状態と数えた回数を、Prometheus の text format (0.0.4) で書く。

use std::fmt::Write as _;

use crate::controller::{ConnectionCounts, ConnectionMode, ConnectionState, ReconnectResult};

pub(crate) const CONTENT_TYPE: &str = "text/plain; version=0.0.4; charset=utf-8";

/// label の値は、今は起きていない値と 0 回のものも書く (series が途中から現れると、rate と increase が最初の増加を数えない)。
pub(crate) fn render(state: ConnectionState, mode: ConnectionMode, counts: &ConnectionCounts) -> String {
    let mut text = String::new();
    write_metric(
        &mut text,
        "switch2_controller_state",
        "gauge",
        "接続の状態 (/api/status の state)。今の状態の series だけが 1",
        ConnectionState::ALL.map(|value| (label("state", value.as_str()), u64::from(value == state))),
    );
    write_metric(
        &mut text,
        "switch2_controller_mode",
        "gauge",
        "API が保とうとする接続 (/api/status の mode)。今の mode の series だけが 1",
        ConnectionMode::ALL.map(|value| (label("mode", value.as_str()), u64::from(value == mode))),
    );
    write_metric(
        &mut text,
        "switch2_controller_reconnect_attempts_total",
        "counter",
        "こちらから Switch へ再接続した試行の数 (結果ごと)",
        ReconnectResult::ALL.map(|result| {
            let count = counts.reconnect_attempts.get(&result).copied().unwrap_or_default();
            (label("result", result.as_str()), count)
        }),
    );
    write_metric(
        &mut text,
        "switch2_controller_adapter_resets_total",
        "counter",
        "Switch とつながらないので Bluetooth アダプタを USB でリセットしようとした数 (リセットに失敗しても数える)",
        [(String::new(), counts.adapter_resets)],
    );
    write_metric(
        &mut text,
        "switch2_controller_crashes_total",
        "counter",
        "controller が失敗で止まった (state が crashed になった) 数",
        [(String::new(), counts.crashes)],
    );
    write_metric(
        &mut text,
        "switch2_controller_adapter_unavailable_total",
        "counter",
        "API が接続を保つ処理で、Bluetooth アダプタを使えなかった (bluetoothd が応答しない・アダプタが無い等) 数",
        [(String::new(), counts.adapter_unavailable)],
    );
    text
}

/// `value` は escape しないので、`"`・`\`・改行を含まない値を渡す。
fn label(name: &str, value: &str) -> String {
    format!("{{{name}=\"{value}\"}}")
}

/// `samples` は、label の組 (無ければ空) と値。
fn write_metric<const N: usize>(text: &mut String, name: &str, kind: &str, help: &str, samples: [(String, u64); N]) {
    let _ = writeln!(text, "# HELP {name} {help}\n# TYPE {name} {kind}");
    for (labels, value) in samples {
        let _ = writeln!(text, "{name}{labels} {value}");
    }
}
