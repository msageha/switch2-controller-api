/**
 * API (`api/src/switch2_controller_api/api.py`) の呼び出し。
 *
 * 型は API の schema に合わせて手で書く。API は import の時点で D-Bus の library を要るので、手元 (macOS) では
 * OpenAPI を書き出して型を生成できない。
 */

/**
 * 応答が止まったときに画面が待ち続けないよう、どの要求にも期限を付ける。controller を作り直している間は、
 * /api/status を含む要求が作り終えるまで待たされ、bluetoothd が応答しないと 60 秒を超えうるので、それより長くする。
 */
const REQUEST_TIMEOUT_MS = 90_000;

const HTTP_BAD_GATEWAY = 502;
const HTTP_GATEWAY_TIMEOUT = 504;
/** 0 は API から応答を得られなかった失敗 (ApiError の status)。 */
const OUTCOME_UNKNOWN_STATUSES: ReadonlySet<number> = new Set([
  0,
  HTTP_BAD_GATEWAY,
  HTTP_GATEWAY_TIMEOUT,
]);

/** FastAPI の誤りの応答の detail を読む。422 の detail は誤りの配列 (`{ loc, msg }`) になる。 */
function detailOf(body: unknown): string | null {
  if (typeof body !== "object" || body === null || !("detail" in body)) {
    return null;
  }
  const { detail } = body;
  if (typeof detail === "string") {
    return detail;
  }
  if (Array.isArray(detail)) {
    return detail
      .map((error: unknown) =>
        typeof error === "object" && error !== null && "msg" in error ? String(error.msg) : "",
      )
      .filter((message) => message !== "")
      .join("\n");
  }
  return null;
}

/**
 * 呼び出し元の中断 (signal) と期限の両方で止まる要求を送り、成功の応答の body の文字列を返す。
 * 呼び出し元が中断したときは fetch の reject をそのまま投げ、それ以外の失敗は ApiError にする。
 * AbortSignal.any は Safari 17.4 より前に無いので、自前で合成する。
 */
async function request(
  method: "GET" | "POST",
  path: string,
  { body, signal }: { body?: object; signal?: AbortSignal } = {},
): Promise<string> {
  const timeout = AbortSignal.timeout(REQUEST_TIMEOUT_MS);
  const controller = new AbortController();
  for (const source of signal === undefined ? [timeout] : [signal, timeout]) {
    source.addEventListener("abort", () => controller.abort(source.reason), { once: true });
  }
  let response: Response;
  let text: string;
  try {
    response = await fetch(path, {
      method,
      signal: controller.signal,
      ...(body === undefined
        ? {}
        : { body: JSON.stringify(body), headers: { "Content-Type": "application/json" } }),
    });
    text = await response.text();
  } catch (cause) {
    if (signal?.aborted === true) {
      throw cause;
    }
    const message = timeout.aborted ? "timed out" : String(cause);
    throw new ApiError(`the API could not be reached: ${message}`, {
      status: 0,
      timedOut: timeout.aborted,
      cause,
    });
  }
  if (response.ok) {
    return text;
  }
  const retryAfter = Number(response.headers.get("Retry-After"));
  throw new ApiError(`HTTP ${response.status}`, {
    status: response.status,
    detail: detailOf(parseOrNull(text)),
    retryAfter: Number.isFinite(retryAfter) && retryAfter > 0 ? retryAfter : null,
  });
}

/** reverse proxy の誤りのページなど、JSON でない誤りの応答は null にする (本文は理由として出さない)。 */
function parseOrNull(text: string): unknown {
  try {
    return JSON.parse(text);
  } catch {
    return null;
  }
}

/** 応答の形は API の response model が決めるので、ここでは検査しない。 */
async function requestStatus(...args: Parameters<typeof request>): Promise<Status> {
  return JSON.parse(await request(...args));
}

export type ConnectionState =
  | "disconnected"
  | "initializing"
  | "connecting"
  | "reconnecting"
  | "connected"
  | "crashed";

export type ConnectionMode = "reconnect" | "pairing" | "stopped";

export type Button =
  | "a"
  | "b"
  | "x"
  | "y"
  | "l"
  | "r"
  | "zl"
  | "zr"
  | "plus"
  | "minus"
  | "home"
  | "capture"
  | "l3"
  | "r3"
  | "up"
  | "down"
  | "left"
  | "right";

export type Stick = "left" | "right";

export interface BluetoothStatus {
  adapter_address: string | null;
  switch_paired: boolean | null;
  switch_bonded: boolean | null;
  switch_connected: boolean | null;
}

export interface Status {
  state: ConnectionState;
  mode: ConnectionMode;
  switch_address: string | null;
  error: string | null;
  player: number | null;
  pending_input_seconds: number;
  bluetooth: BluetoothStatus | null;
}

export class ApiError extends Error {
  /** API から応答を得られなかった失敗 (通信断・期限切れ) は 0。 */
  readonly status: number;

  /** 期限までに応答が無かったか。API に届いて処理が進んだかは分からない。 */
  readonly timedOut: boolean;

  /** API が返した失敗の理由。422 では項目ごとの誤りを改行でつなぐ。 */
  readonly detail: string | null;

  /** 429 で、入力を受け付けられるようになるまでの見込みの秒数。 */
  readonly retryAfter: number | null;

  constructor(
    message: string,
    {
      status,
      timedOut = false,
      detail = null,
      retryAfter = null,
      ...options
    }: ErrorOptions & {
      status: number;
      timedOut?: boolean;
      detail?: string | null;
      retryAfter?: number | null;
    },
  ) {
    super(message, options);
    this.name = "ApiError";
    this.status = status;
    this.timedOut = timedOut;
    this.detail = detail;
    this.retryAfter = retryAfter;
  }

  /**
   * API に届いて処理が進んだかが分からない失敗。通信断・期限切れと、reverse proxy が API を待ちきれなかった応答。
   * 送り直すと 2 回実行されうる。
   */
  get outcomeUnknown(): boolean {
    return OUTCOME_UNKNOWN_STATUSES.has(this.status);
  }
}

export function fetchStatus(signal: AbortSignal): Promise<Status> {
  return requestStatus("GET", "/api/status", { signal });
}

/** 接続を変える操作は、どれも変えた後の状態を返す。 */
export function pair(): Promise<Status> {
  return requestStatus("POST", "/api/pair");
}

/** switchAddress を省くと、今の再接続の対象へ接続し直す。 */
export function reconnect(switchAddress: string | null): Promise<Status> {
  return requestStatus(
    "POST",
    "/api/reconnect",
    switchAddress === null ? {} : { body: { switch_address: switchAddress } },
  );
}

export function disconnect(): Promise<Status> {
  return requestStatus("POST", "/api/disconnect");
}

export async function press(buttons: readonly Button[], duration: number): Promise<void> {
  await request("POST", "/api/press", { body: { buttons, duration } });
}

export async function tiltStick(
  stick: Stick,
  { x, y, duration }: { x: number; y: number; duration: number },
): Promise<void> {
  await request("POST", "/api/stick", { body: { stick, x, y, duration } });
}

export async function runMacro(macro: string): Promise<void> {
  await request("POST", "/api/macro", { body: { macro } });
}

export async function clearInput(): Promise<void> {
  await request("POST", "/api/clear");
}
