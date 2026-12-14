/// Bluetooth のアダプタを使えない (bluetoothd に問い合わせられない、アダプタが無い、kernel が命令を受け付けない等)。
#[derive(Debug, Clone, thiserror::Error)]
#[error("{0}")]
pub struct AdapterUnavailableError(pub String);

/// API の要求を受け付けられない理由。HTTP の応答の status は [`crate::app`] が決める。
#[derive(Debug, thiserror::Error)]
pub enum RequestError {
    /// 再接続の対象の Switch に接続していない (再接続の対象が無いときを含む)
    #[error("{0}")]
    NotConnected(String),
    /// Switch に接続していて、接続し直すと、link key が無いので Switch から接続してくるまで戻らない
    #[error("{0}")]
    AlreadyConnected(String),
    /// 要求に付いた input_epoch が今の値と違う (読んだ後に、接続が変わったか、入力が止められた)
    #[error("the connection changed or the input was cleared after input_epoch was read; read /api/status again")]
    StaleInputEpoch,
    #[error(transparent)]
    AdapterUnavailable(#[from] AdapterUnavailableError),
    /// 実行を待つ入力が多すぎる。`retry_after` は受け付けられるようになるまでの見込み
    #[error("{message}")]
    InputBacklog {
        message: String,
        retry_after: std::time::Duration,
    },
}
