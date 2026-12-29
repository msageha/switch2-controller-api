//! Linux の Bluetooth アダプタで Pro Controller を模し、Nintendo Switch 2 にボタンとスティックの入力を HTTP で送る API。

pub mod api;
pub mod app;
pub mod bluetooth;
pub mod bluez;
pub mod controller;
pub mod errors;
pub mod input_macro;
mod metrics;
mod named_variants;
pub mod saved_target;
pub mod settings;
pub mod system;
pub mod systemd;
pub mod web;
