//! /api の endpoint: 要求の body の検証、Controller の呼び出し、応答の形と OpenAPI の schema。

use std::sync::Arc;

use axum::Json;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Serialize;
use serde_json::{Map, Value};
use utoipa::{OpenApi, ToSchema};

use crate::bluetooth::Address;
use crate::bluez::BluetoothStatus;
use crate::controller::{ConnectionMode, ConnectionState, Controller, Status};
use crate::errors::RequestError;
use crate::input_macro::{Button, MAX_MACRO_LENGTH, MAX_STEP_SECONDS, Macro, Stick};

#[derive(OpenApi)]
#[openapi(
    info(
        title = "Switch 2 Controller API",
        description = "Bluetooth で Pro Controller を模し、Nintendo Switch 2 に入力を送る API。",
        version = "0.1.0",
    ),
    paths(health, status, pair, reconnect, disconnect, press, stick, run_macro, clear),
    components(schemas(ValidationErrorItem))
)]
pub(crate) struct ApiDoc;

/// 状態を変えない要求の、Controller の呼び出しを待つ間に event loop を止めないよう、blocking の thread で呼ぶ。
async fn blocking<T: Send + 'static>(
    controller: &Arc<Controller>,
    call: impl FnOnce(&Controller) -> T + Send + 'static,
) -> T {
    let controller = Arc::clone(controller);
    tokio::task::spawn_blocking(move || call(&controller))
        .await
        .expect("the controller call does not panic")
}

#[derive(Serialize, ToSchema)]
pub(crate) struct HealthResponse {
    status: &'static str,
}

/// Bluetooth には触れず、サーバーの生存だけを返す。
#[utoipa::path(get, path = "/api/health", tag = "system", responses((status = 200, body = HealthResponse)))]
pub(crate) async fn health() -> Json<HealthResponse> {
    Json(HealthResponse { status: "ok" })
}

#[derive(Serialize, ToSchema)]
pub(crate) struct BluetoothStatusResponse {
    /// 使っているアダプタの address。controller が無いとき (作る前と /api/disconnect の後) は null
    #[schema(value_type = Option<String>, required = true)]
    adapter_address: Option<Address>,
    /// BlueZ が再接続の対象とペアリングしているか。対象が無いときは null
    #[schema(required = true)]
    switch_paired: Option<bool>,
    /// 再接続の対象の link key を、この API か BlueZ が保存しているか。true なら、切断の後に同じ Switch への再接続 (最大 2 回) が
    /// 失敗しても、こちらから再接続を試し続ける (失敗した直後は 10 秒の間隔から始め、続けて失敗するたびに倍にして
    /// RETRY_INTERVAL まで延ばし、接続するか /api/reconnect を受けると 10 秒から数え直す)。false なら Switch からの接続を
    /// 待ち受ける。Switch 2 はペアリングで No Bonding を指定するので BlueZ は link key を保存しないが、この API はペアリングで
    /// 決まった key を保存する。対象が無いときは null
    #[schema(required = true)]
    switch_bonded: Option<bool>,
    /// 再接続の対象と Bluetooth でつながっているか。対象が無いときは null
    #[schema(required = true)]
    switch_connected: Option<bool>,
}

impl From<BluetoothStatus> for BluetoothStatusResponse {
    fn from(status: BluetoothStatus) -> Self {
        Self {
            adapter_address: status.adapter_address,
            switch_paired: status.switch_paired,
            switch_bonded: status.switch_bonded,
            switch_connected: status.switch_connected,
        }
    }
}

#[derive(Serialize, ToSchema)]
pub(crate) struct StatusResponse {
    state: ConnectionState,
    mode: ConnectionMode,
    /// 再接続の対象の Switch (英字は大文字)。/api/pair の後に最初に接続した Switch か、/api/reconnect で渡した address に替わる
    #[schema(value_type = Option<String>, required = true)]
    switch_address: Option<Address>,
    /// 直近の接続の失敗の理由。Switch に接続すると null に戻る
    #[schema(required = true)]
    error: Option<String>,
    /// Switch が割り当てた player 番号 (1〜4)。接続していなければ null
    #[schema(required = true)]
    player: Option<u8>,
    /// 実行中と実行を待つ入力が終わるまでの見込みの秒数。接続していなければ 0。60 を超えている間、入力は 429 で断られる
    pending_input_seconds: f64,
    /// 入力を送ってよい状態の識別子。接続が替わったとき (同じ Switch への再接続と API の起動し直しを含む) と、/api/clear で
    /// 入力を止めたときに変わる。入力に付けて送ると、その後に変わっていれば送らずに 409 を返す。接続していなければ null
    #[schema(required = true)]
    input_epoch: Option<String>,
    /// BlueZ から読んだ状態 (switch_bonded は、この API が残した link key も含む)。bluetoothd に問い合わせられないときは null
    #[schema(required = true)]
    bluetooth: Option<BluetoothStatusResponse>,
}

impl From<Status> for StatusResponse {
    fn from(status: Status) -> Self {
        Self {
            state: status.state,
            mode: status.mode,
            switch_address: status.switch_address,
            error: status.error,
            player: status.player,
            pending_input_seconds: status.pending_input_seconds,
            input_epoch: status.input_epoch,
            bluetooth: status.bluetooth.map(Into::into),
        }
    }
}

#[utoipa::path(get, path = "/api/status", tag = "connection", responses((status = 200, body = StatusResponse)))]
pub(crate) async fn status(State(controller): State<Arc<Controller>>) -> Json<StatusResponse> {
    Json(blocking(&controller, Controller::status).await.into())
}

#[derive(Serialize, ToSchema)]
pub(crate) struct ErrorResponse {
    /// 失敗の理由
    detail: String,
}

/// 今の接続を切ってペアリングを待つ (mode は pairing)。Switch 2 で「コントローラー」→「持ちかた/順番を変える」を開くと接続される。
///
/// 最初に接続した Switch を再接続の対象にする。それまでは今の対象を残し、待ち受けが落ちたら作り直す。
#[utoipa::path(
    post,
    path = "/api/pair",
    tag = "connection",
    responses(
        (
            status = 202,
            body = StatusResponse,
            description = "待ち受けの今の状態。作る途中で controller が止まったときは state が crashed で、error に理由がある \
                           (RETRY_INTERVAL ごとに作り直す)"
        ),
        (
            status = 503,
            body = ErrorResponse,
            description = "bluetoothd に問い合わせられないか、使えるアダプタが無いか、kernel が再接続の対象との接続の切断や \
                           link key の戻しに失敗し、待ち受けを作り始められない。今の接続は切り、mode は pairing のまま、\
                           RETRY_INTERVAL ごとに待ち受けを作り直す"
        ),
    )
)]
pub(crate) async fn pair(
    State(controller): State<Arc<Controller>>,
) -> Result<(StatusCode, Json<StatusResponse>), RequestError> {
    let status = blocking(&controller, |controller| {
        controller.pair()?;
        Ok::<_, RequestError>(controller.status())
    })
    .await?;
    Ok((StatusCode::ACCEPTED, Json(status.into())))
}

#[derive(ToSchema)]
pub(crate) struct ReconnectRequest {
    /// 省略すると、今の再接続の対象へ接続し直す
    #[schema(value_type = Option<String>, pattern = r"^[0-9A-Fa-f]{2}(:[0-9A-Fa-f]{2}){5}$")]
    switch_address: Option<Address>,
}

impl ReconnectRequest {
    /// 省いた body は None。
    fn from_body(headers: &HeaderMap, body: &Bytes) -> Result<Option<Self>, ValidationErrors> {
        let Some(mut fields) = Fields::of_optional_body(headers, body)? else {
            return Ok(None);
        };
        let switch_address = fields.optional_address("switch_address");
        fields.finish()?;
        Ok(Some(Self {
            switch_address: switch_address.expect("checked"),
        }))
    }
}

/// 再接続の対象の Switch へ接続し直し、mode を reconnect に戻す。body は省略できる。
///
/// switch_address を渡すと、その Switch を再接続の対象にする。
/// link key を保存している Switch (API が使うアダプタでのペアリングで API が受け取った key か、BlueZ が保存した key がある
/// Switch。API が起動し直しても残るのは、再接続の対象の key だけ) へは、こちらから接続し直す。
/// Switch がスリープ中や「持ちかた/順番を変える」の画面では接続できない。保存していない Switch には、こちらから接続せず、
/// 本体からの再接続を待ち受け直す。
/// 接続していると、今の接続を切って本体から接続してくるまで操作できなくなるので、409 で断る。
#[utoipa::path(
    post,
    path = "/api/reconnect",
    tag = "connection",
    request_body(content = Option<ReconnectRequest>),
    responses(
        (
            status = 202,
            body = StatusResponse,
            description = "再接続か待ち受けの今の状態。作る途中で controller が止まったときは state が crashed で、error に理由が\
                           ある (RETRY_INTERVAL 秒以内に作り直す)"
        ),
        (
            status = 409,
            body = ErrorResponse,
            description = "switch_address を省いたが再接続の対象が無い。または Switch に接続していて、接続し直す相手の link key が\
                           無い (先に /api/disconnect を送る)"
        ),
        (status = 422, body = ValidationErrorResponse),
        (
            status = 503,
            body = ErrorResponse,
            description = "bluetoothd に問い合わせられないか、使えるアダプタが無いか、kernel が対象との接続の切断や link key の\
                           戻しに失敗した。link key の有無を問い合わせられなかったときは、何も変えない。controller を作り始め\
                           られなかったときは、今の接続を切り、対象と mode を変えたうえで、RETRY_INTERVAL ごとに作り直す"
        ),
    )
)]
pub(crate) async fn reconnect(
    State(controller): State<Arc<Controller>>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<(StatusCode, Json<StatusResponse>), Response> {
    let switch_address = ReconnectRequest::from_body(&headers, &body)?.and_then(|request| request.switch_address);
    let status = blocking(&controller, move |controller| {
        controller.reconnect(switch_address)?;
        Ok::<_, RequestError>(controller.status())
    })
    .await
    .map_err(IntoResponse::into_response)?;
    Ok((StatusCode::ACCEPTED, Json(status.into())))
}

/// 接続を切り、/api/reconnect か /api/pair を送るまで接続しない (mode は stopped)。再接続の対象は残す。
#[utoipa::path(post, path = "/api/disconnect", tag = "connection", responses((status = 200, body = StatusResponse)))]
pub(crate) async fn disconnect(State(controller): State<Arc<Controller>>) -> Json<StatusResponse> {
    let status = blocking(&controller, |controller| {
        controller.disconnect();
        controller.status()
    })
    .await;
    Json(status.into())
}

#[derive(ToSchema)]
pub(crate) struct PressRequest {
    /// 同時に押すボタン
    #[schema(min_items = 1)]
    buttons: Vec<Button>,
    /// 押し続ける秒数
    #[schema(default = 0.1, exclusive_minimum = 0, maximum = 60, required = false)]
    duration: f64,
    /// 入力を作ったときに読んだ input_epoch (/api/status か /api/clear の応答)。今の値と違えば、送らずに 409 を返す
    /// (入力を作った後に接続が替わったか、入力が止められた)。省くと確かめない。null は受け付けない
    #[schema(value_type = String, required = false)]
    input_epoch: Option<String>,
}

impl PressRequest {
    fn from_body(headers: &HeaderMap, body: &Bytes) -> Result<Self, ValidationErrors> {
        let mut fields = Fields::of_required_body(headers, body)?;
        let buttons = fields.buttons("buttons");
        let duration = fields.duration("duration", 0.1);
        let input_epoch = fields.input_epoch();
        fields.finish()?;
        Ok(Self {
            buttons: buttons.expect("checked"),
            duration: duration.expect("checked"),
            input_epoch: input_epoch.expect("checked"),
        })
    }
}

#[derive(ToSchema)]
pub(crate) struct StickRequest {
    /// 倒すスティック
    stick: Stick,
    /// 右が正
    #[schema(minimum = -100, maximum = 100)]
    x: i8,
    /// 上が正
    #[schema(minimum = -100, maximum = 100)]
    y: i8,
    /// 倒し続ける秒数
    #[schema(default = 0.3, exclusive_minimum = 0, maximum = 60, required = false)]
    duration: f64,
    /// 入力を作ったときに読んだ input_epoch (/api/status か /api/clear の応答)。今の値と違えば、送らずに 409 を返す
    /// (入力を作った後に接続が替わったか、入力が止められた)。省くと確かめない。null は受け付けない
    #[schema(value_type = String, required = false)]
    input_epoch: Option<String>,
}

impl StickRequest {
    fn from_body(headers: &HeaderMap, body: &Bytes) -> Result<Self, ValidationErrors> {
        let mut fields = Fields::of_required_body(headers, body)?;
        let stick = fields.stick("stick");
        let x = fields.stick_position("x");
        let y = fields.stick_position("y");
        let duration = fields.duration("duration", 0.3);
        let input_epoch = fields.input_epoch();
        fields.finish()?;
        Ok(Self {
            stick: stick.expect("checked"),
            x: x.expect("checked"),
            y: y.expect("checked"),
            duration: duration.expect("checked"),
            input_epoch: input_epoch.expect("checked"),
        })
    }
}

#[derive(ToSchema)]
pub(crate) struct MacroRequest {
    /// 1 行に、同時に入れる入力と、それを続ける秒数を書く (例: `A B 0.1s`、`L_STICK@+100-050 0.5s`、待つだけなら `0.2s`)。
    /// 入力は A B X Y L R ZL ZR PLUS MINUS HOME CAPTURE L_STICK_PRESS R_STICK_PRESS DPAD_UP DPAD_DOWN DPAD_LEFT DPAD_RIGHT と、
    /// `L_STICK@`・`R_STICK@` に x と y (右・上が正、±100 まで) を符号付きの 3 桁で付けたもの。
    /// 1 行に同じボタンを重ねて書くと 1 回書いたのと同じで、同じスティックを重ねて書くと後に書いた値を使う。
    /// `LOOP <回数>` は続く行を回数 (0〜99999) だけ繰り返し、`HOLD <入力>` は続く行の間その入力を押し続ける (前後に、その入力だけの
    /// 0.05 秒の行が入る)。同じスティックを HOLD と続く行の両方で指定すると、続く行の値を使う。
    /// 続く行はそれより深く字下げ (空白かタブ) し、同じ段の行は同じ字下げにする。入れ子は 16 段まで。
    /// 語は空白かタブで区切る (いくつ続けてもよい)。行末の空白・タブと、空の行は無視する。
    /// `#` で始まる行 (前に字下げがあってもよい) はコメントとして無視する。
    /// 改行は LF か CRLF に限り、コメント以外の行は表示できる ASCII 文字とタブに限る。
    /// 秒数は小数 3 桁・1 行 60 秒まで。
    /// 最後の行で入力を押したままなら、続けて送った入力とつながらないよう 0.05 秒離す行を足す。
    /// LOOP と HOLD を展開した後の行数は、足した行を含めて 1〜10000 行
    #[schema(value_type = String, min_length = 1, max_length = 65536)]
    r#macro: Macro,
    /// 入力を作ったときに読んだ input_epoch (/api/status か /api/clear の応答)。今の値と違えば、送らずに 409 を返す
    /// (入力を作った後に接続が替わったか、入力が止められた)。省くと確かめない。null は受け付けない
    #[schema(value_type = String, required = false)]
    input_epoch: Option<String>,
}

impl MacroRequest {
    fn from_body(headers: &HeaderMap, body: &Bytes) -> Result<Self, ValidationErrors> {
        let mut fields = Fields::of_required_body(headers, body)?;
        let input = fields.macro_source("macro");
        let input_epoch = fields.input_epoch();
        fields.finish()?;
        Ok(Self {
            r#macro: input.expect("checked"),
            input_epoch: input_epoch.expect("checked"),
        })
    }
}

#[derive(Serialize, ToSchema)]
pub(crate) struct QueuedResponse {
    /// 入力の列に積んだ入力の ID。Switch への到達や完了は示さない
    macro_id: String,
}

async fn send_input(
    controller: &Arc<Controller>,
    input: Macro,
    input_epoch: Option<String>,
) -> Result<(StatusCode, Json<QueuedResponse>), Response> {
    let macro_id = blocking(controller, move |controller| {
        controller.send_input(input, input_epoch.as_deref())
    })
    .await
    .map_err(IntoResponse::into_response)?;
    Ok((StatusCode::ACCEPTED, Json(QueuedResponse { macro_id })))
}

#[utoipa::path(
    post,
    path = "/api/press",
    tag = "input",
    request_body = PressRequest,
    responses(
        (status = 202, body = QueuedResponse),
        (status = 409, body = ErrorResponse, description = "Switch に接続していない。または input_epoch が今の値と違う"),
        (status = 422, body = ValidationErrorResponse),
        (
            status = 429,
            body = ErrorResponse,
            description = "実行を待つ入力が 60 秒分を超えている。Retry-After の秒数だけ待って送り直すか、/api/clear で捨てる \
                           (clear すると input_epoch が変わるので、input_epoch を付けるなら clear の応答の値で入力を作り直す)",
            headers(("Retry-After" = i64, description = "入力を受け付けられるようになるまでの見込みの秒数"))
        ),
    )
)]
pub(crate) async fn press(
    State(controller): State<Arc<Controller>>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<(StatusCode, Json<QueuedResponse>), Response> {
    let request = PressRequest::from_body(&headers, &body)?;
    let input = Macro::press(&request.buttons, request.duration);
    send_input(&controller, input, request.input_epoch).await
}

#[utoipa::path(
    post,
    path = "/api/stick",
    tag = "input",
    request_body = StickRequest,
    responses(
        (status = 202, body = QueuedResponse),
        (status = 409, body = ErrorResponse, description = "Switch に接続していない。または input_epoch が今の値と違う"),
        (status = 422, body = ValidationErrorResponse),
        (
            status = 429,
            body = ErrorResponse,
            description = "実行を待つ入力が 60 秒分を超えている。Retry-After の秒数だけ待って送り直すか、/api/clear で捨てる",
            headers(("Retry-After" = i64, description = "入力を受け付けられるようになるまでの見込みの秒数"))
        ),
    )
)]
pub(crate) async fn stick(
    State(controller): State<Arc<Controller>>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<(StatusCode, Json<QueuedResponse>), Response> {
    let request = StickRequest::from_body(&headers, &body)?;
    let input = Macro::stick(request.stick, request.x, request.y, request.duration);
    send_input(&controller, input, request.input_epoch).await
}

#[utoipa::path(
    post,
    path = "/api/macro",
    tag = "input",
    request_body = MacroRequest,
    responses(
        (status = 202, body = QueuedResponse),
        (status = 409, body = ErrorResponse, description = "Switch に接続していない。または input_epoch が今の値と違う"),
        (
            status = 422,
            body = ValidationErrorResponse,
            description = "body が誤っている。macro の書式の誤りは、理由 (行に原因があれば行番号) を msg に入れる"
        ),
        (
            status = 429,
            body = ErrorResponse,
            description = "実行を待つ入力が 60 秒分を超えている。Retry-After の秒数だけ待って送り直すか、/api/clear で捨てる",
            headers(("Retry-After" = i64, description = "入力を受け付けられるようになるまでの見込みの秒数"))
        ),
    )
)]
pub(crate) async fn run_macro(
    State(controller): State<Arc<Controller>>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<(StatusCode, Json<QueuedResponse>), Response> {
    let request = MacroRequest::from_body(&headers, &body)?;
    send_input(&controller, request.r#macro, request.input_epoch).await
}

#[derive(ToSchema)]
pub(crate) struct ClearRequest {
    /// 入力を作ったときに読んだ input_epoch (/api/status か /api/clear の応答)。今の値と違えば、止めずに 409 を返す。
    /// 省くと確かめない。null は受け付けない
    #[schema(value_type = String, required = false)]
    input_epoch: Option<String>,
}

impl ClearRequest {
    /// 省いた body は None。
    fn from_body(headers: &HeaderMap, body: &Bytes) -> Result<Option<Self>, ValidationErrors> {
        let Some(mut fields) = Fields::of_optional_body(headers, body)? else {
            return Ok(None);
        };
        let input_epoch = fields.input_epoch();
        fields.finish()?;
        Ok(Some(Self {
            input_epoch: input_epoch.expect("checked"),
        }))
    }
}

#[derive(Serialize, ToSchema)]
pub(crate) struct ClearResponse {
    /// 止めた後の input_epoch。この後に作る入力に付ける。接続していなければ null
    #[schema(required = true)]
    input_epoch: Option<String>,
}

/// 実行中と待ち行列の入力を捨て、押している入力を離す。接続は保つ。input_epoch が変わるので、止める前に作った入力は
/// input_epoch を付けて送ると断られる。body は省略できる。
///
/// input_epoch を付けると、その値のときだけ止める。止めたかが分からない失敗 (応答が届かない等) の後に同じ値で送り直すと、
/// 前の要求が処理済みなら 409、まだなら止め、後から届いた前の要求は値が合わずに何もしない。
///
/// Switch に接続していなければ何もせず、input_epoch を null で返す (積んだ入力は切断のときに捨てている)。input_epoch を
/// 付けていれば 409 を返す。
#[utoipa::path(
    post,
    path = "/api/clear",
    tag = "input",
    request_body(content = Option<ClearRequest>),
    responses(
        (status = 202, body = ClearResponse),
        (
            status = 409,
            body = ErrorResponse,
            description = "input_epoch が今の値と違う (読んだ後に止められたか、接続が替わった。接続していないときを含む)。\
                           止めずに断る"
        ),
        (status = 422, body = ValidationErrorResponse),
    )
)]
pub(crate) async fn clear(
    State(controller): State<Arc<Controller>>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<(StatusCode, Json<ClearResponse>), Response> {
    let input_epoch = ClearRequest::from_body(&headers, &body)?.and_then(|request| request.input_epoch);
    let input_epoch = blocking(&controller, move |controller| {
        controller.clear_input(input_epoch.as_deref())
    })
    .await
    .map_err(IntoResponse::into_response)?;
    Ok((StatusCode::ACCEPTED, Json(ClearResponse { input_epoch })))
}

/// body の 1 つの誤り。
#[derive(Serialize, ToSchema)]
pub(crate) struct ValidationErrorItem {
    /// 誤りの種類
    r#type: &'static str,
    /// 誤りのある場所 (`["body", "<field>"]` 等)
    loc: Vec<Value>,
    /// 誤りの理由
    msg: String,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct ValidationErrorResponse {
    detail: Vec<ValidationErrorItem>,
}

/// 422 で返す body の誤り。入力の値は写さない (64 KiB までの macro をそのまま返さない)。
pub(crate) struct ValidationErrors(Vec<ValidationErrorItem>);

impl ValidationErrors {
    fn one(r#type: &'static str, loc: Vec<Value>, msg: impl Into<String>) -> Self {
        Self(vec![ValidationErrorItem {
            r#type,
            loc,
            msg: msg.into(),
        }])
    }
}

impl IntoResponse for ValidationErrors {
    fn into_response(self) -> Response {
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(ValidationErrorResponse { detail: self.0 }),
        )
            .into_response()
    }
}

/// JSON の object の body。`required` でなければ、空の body と null を None にする。
fn parse_object(headers: &HeaderMap, body: &Bytes, required: bool) -> Result<Option<Fields>, ValidationErrors> {
    let not_an_object = || {
        ValidationErrors::one(
            "model_attributes_type",
            vec!["body".into()],
            "Input should be a valid dictionary or object to extract fields from",
        )
    };
    if body.is_empty() {
        return if required {
            Err(ValidationErrors::one("missing", vec!["body".into()], "Field required"))
        } else {
            Ok(None)
        };
    }
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|content_type| content_type.to_str().ok());
    if !content_type.is_some_and(is_json) {
        return Err(not_an_object());
    }
    let value: Value = serde_json::from_slice(body).map_err(|error| {
        ValidationErrors::one(
            "json_invalid",
            vec!["body".into(), error.column().into()],
            format!("JSON decode error at line {} column {}", error.line(), error.column()),
        )
    })?;
    match value {
        Value::Object(map) => Ok(Some(Fields {
            map,
            errors: Vec::new(),
        })),
        Value::Null if !required => Ok(None),
        _ => Err(not_an_object()),
    }
}

/// media type が JSON (`application/json` か、`application/` の `+json` で終わる subtype) か。
fn is_json(content_type: &str) -> bool {
    let media_type = content_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    let Some((kind, subtype)) = media_type.split_once('/') else {
        return false;
    };
    // type と subtype は RFC 9110 の token (HTTP の区切り文字を含まない文字列)
    let is_token = |text: &str| {
        !text.is_empty()
            && text
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&byte))
    };
    is_token(kind) && is_token(subtype) && kind == "application" && (subtype == "json" || subtype.ends_with("+json"))
}

/// body の object の field を、型と範囲を確かめて読む。誤りは溜め、[`Fields::finish`] でまとめて返す。
struct Fields {
    map: Map<String, Value>,
    errors: Vec<ValidationErrorItem>,
}

impl Fields {
    fn of_required_body(headers: &HeaderMap, body: &Bytes) -> Result<Self, ValidationErrors> {
        Ok(parse_object(headers, body, true)?.expect("a required body is present"))
    }

    fn of_optional_body(headers: &HeaderMap, body: &Bytes) -> Result<Option<Self>, ValidationErrors> {
        parse_object(headers, body, false)
    }

    fn error<T>(&mut self, field: &str, r#type: &'static str, msg: impl Into<String>) -> Option<T> {
        self.errors.push(ValidationErrorItem {
            r#type,
            loc: vec!["body".into(), field.into()],
            msg: msg.into(),
        });
        None
    }

    fn finish(self) -> Result<(), ValidationErrors> {
        if self.errors.is_empty() {
            Ok(())
        } else {
            Err(ValidationErrors(self.errors))
        }
    }

    fn required_field(&mut self, field: &str) -> Option<Value> {
        match self.map.remove(field) {
            Some(value) => Some(value),
            None => self.error(field, "missing", "Field required"),
        }
    }

    fn buttons(&mut self, field: &str) -> Option<Vec<Button>> {
        let Value::Array(items) = self.required_field(field)? else {
            return self.error(field, "list_type", "Input should be a valid list");
        };
        if items.is_empty() {
            return self.error(
                field,
                "too_short",
                "List should have at least 1 item after validation, not 0",
            );
        }
        let mut buttons = Vec::with_capacity(items.len());
        for (index, item) in items.iter().enumerate() {
            match item.as_str().and_then(button_from_name) {
                Some(button) => buttons.push(button),
                None => {
                    self.errors.push(ValidationErrorItem {
                        r#type: "enum",
                        loc: vec!["body".into(), field.into(), index.into()],
                        msg: format!("Input should be one of {}", button_names()),
                    });
                }
            }
        }
        (buttons.len() == items.len()).then_some(buttons)
    }

    fn stick(&mut self, field: &str) -> Option<Stick> {
        let value = self.required_field(field)?;
        match value.as_str() {
            Some("left") => Some(Stick::Left),
            Some("right") => Some(Stick::Right),
            _ => self.error(field, "enum", "Input should be 'left' or 'right'"),
        }
    }

    /// -100〜100 の整数。
    fn stick_position(&mut self, field: &str) -> Option<i8> {
        let value = self.required_field(field)?;
        let Some(number) = value.as_f64() else {
            return self.error(field, "int_type", "Input should be a valid integer");
        };
        if number.fract() != 0.0 {
            return self.error(
                field,
                "int_from_float",
                "Input should be a valid integer, got a number with a fractional part",
            );
        }
        if number < -100.0 {
            return self.error(
                field,
                "greater_than_equal",
                "Input should be greater than or equal to -100",
            );
        }
        if number > 100.0 {
            return self.error(field, "less_than_equal", "Input should be less than or equal to 100");
        }
        #[expect(clippy::cast_possible_truncation)]
        Some(number as i8)
    }

    /// 0 より大きく MAX_STEP_SECONDS 以下の秒数。省くと `default`。
    fn duration(&mut self, field: &str, default: f64) -> Option<f64> {
        let Some(value) = self.map.remove(field) else {
            return Some(default);
        };
        let Some(seconds) = value.as_f64() else {
            return self.error(field, "float_type", "Input should be a valid number");
        };
        if seconds <= 0.0 {
            return self.error(field, "greater_than", "Input should be greater than 0");
        }
        if seconds > MAX_STEP_SECONDS {
            return self.error(
                field,
                "less_than_equal",
                format!("Input should be less than or equal to {MAX_STEP_SECONDS}"),
            );
        }
        Some(seconds)
    }

    fn macro_source(&mut self, field: &str) -> Option<Macro> {
        let Value::String(source) = self.required_field(field)? else {
            return self.error(field, "string_type", "Input should be a valid string");
        };
        let length = source.chars().count();
        if length == 0 {
            return self.error(field, "string_too_short", "String should have at least 1 character");
        }
        if length > MAX_MACRO_LENGTH {
            return self.error(
                field,
                "string_too_long",
                format!("String should have at most {MAX_MACRO_LENGTH} characters"),
            );
        }
        match Macro::parse(&source) {
            Ok(input) => Some(input),
            Err(error) => self.error(field, "value_error", format!("Value error, {error}")),
        }
    }

    /// 省くと確かめない (`Some(None)`)。誤りなら None。null は、接続していないときに読んだ値で、照合せずに積むとその後に接続した Switch へ
    /// 届くので、受け付けない。
    #[expect(clippy::option_option, reason = "外側は誤りの有無、内側は field を省いたか")]
    fn input_epoch(&mut self) -> Option<Option<String>> {
        const FIELD: &str = "input_epoch";
        match self.map.remove(FIELD) {
            None => Some(None),
            Some(Value::String(epoch)) => Some(Some(epoch)),
            Some(Value::Null) => self.error(
                FIELD,
                "value_error",
                "Value error, input_epoch must be a string; omit it to send without the check",
            ),
            Some(_) => self.error(FIELD, "string_type", "Input should be a valid string"),
        }
    }

    /// 省くか null なら `Some(None)`。誤りなら None。
    #[expect(clippy::option_option, reason = "外側は誤りの有無、内側は field を省いたか")]
    fn optional_address(&mut self, field: &str) -> Option<Option<Address>> {
        match self.map.remove(field) {
            None | Some(Value::Null) => Some(None),
            Some(Value::String(text)) => match text.parse() {
                Ok(address) => Some(Some(address)),
                Err(error) => self.error(field, "string_pattern_mismatch", error.to_string()),
            },
            Some(_) => self.error(field, "string_type", "Input should be a valid string"),
        }
    }
}

fn button_from_name(name: &str) -> Option<Button> {
    serde_json::from_value(Value::String(name.to_owned())).ok()
}

/// `'a', 'b', ...` の形のボタンの名前の一覧。
fn button_names() -> String {
    Button::ALL
        .iter()
        .map(|button| format!("{}", serde_json::to_value(button).expect("a button serializes")))
        .map(|name| name.replace('"', "'"))
        .collect::<Vec<_>>()
        .join(", ")
}

impl From<ValidationErrors> for Response {
    fn from(errors: ValidationErrors) -> Self {
        errors.into_response()
    }
}

impl From<RequestError> for Response {
    fn from(error: RequestError) -> Self {
        error.into_response()
    }
}

/// 要求を受け付けられない理由を、HTTP の応答にする。
impl IntoResponse for RequestError {
    fn into_response(self) -> Response {
        let status = match &self {
            Self::NotConnected(_) | Self::AlreadyConnected(_) | Self::StaleInputEpoch => StatusCode::CONFLICT,
            Self::AdapterUnavailable(_) => StatusCode::SERVICE_UNAVAILABLE,
            Self::InputBacklog { .. } => StatusCode::TOO_MANY_REQUESTS,
        };
        let retry_after = match &self {
            Self::InputBacklog { retry_after, .. } => Some(retry_after.ceil().to_string()),
            _ => None,
        };
        let mut response = (
            status,
            Json(ErrorResponse {
                detail: self.to_string(),
            }),
        )
            .into_response();
        if let Some(retry_after) = retry_after {
            response.headers_mut().insert(
                header::RETRY_AFTER,
                retry_after.parse().expect("a number is a header value"),
            );
        }
        response
    }
}
