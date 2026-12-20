import {
  ApiError,
  type Button,
  type ConnectionMode,
  type ConnectionState,
  type Status,
} from "@/api/client";

const HTTP_CONFLICT = 409;
const HTTP_UNPROCESSABLE_CONTENT = 422;
const HTTP_TOO_MANY_REQUESTS = 429;
const HTTP_SERVICE_UNAVAILABLE = 503;

/** read は状態の読み取り (Switch を変えない)、write は Switch や接続を変える操作。 */
type RequestKind = "read" | "write";

function headlineOf(error: ApiError, kind: RequestKind): string {
  const { status, timedOut, retryAfter } = error;
  if (error.outcomeUnknown) {
    let cause = `サーバーへの中継が失敗しました (HTTP ${status})。`;
    if (status === 0) {
      cause = timedOut ? "サーバーから応答がありません。" : "サーバーに接続できません。";
    }
    if (kind === "read") {
      return `${cause}サーバーの電源とネットワークを確かめてください。`;
    }
    return `${cause}入力が届いたかは分かりません。もう一度送ると 2 回実行されることがあるので、Switch の画面を確かめてから送ってください。`;
  }
  switch (status) {
    case HTTP_CONFLICT:
      return "今の接続の状態では、この操作はできません。";
    case HTTP_UNPROCESSABLE_CONTENT:
      return "書き方に誤りがあります。";
    case HTTP_TOO_MANY_REQUESTS:
      return `送るのを待っている入力が多すぎます。${retryAfter ?? "数"} 秒ほど待つか、「入力を止める」を押してから送り直してください。`;
    case HTTP_SERVICE_UNAVAILABLE:
      return "Bluetooth を使えません。しばらく待っても直らなければ、サーバーを確かめてください。";
    default:
      return `サーバーがエラーを返しました (HTTP ${status})。`;
  }
}

/** 接続の設定の見出しに出す、状態の説明。 */
export const STATE_LABELS: Record<ConnectionState, string> = {
  disconnected: "Switch とつながっていません",
  initializing: "準備しています",
  connecting: "Switch からの接続を待っています",
  reconnecting: "Switch につないでいます",
  connected: "Switch とつながっています",
  crashed: "コントローラーが止まりました",
};

/** 画面の上のバーに出す、短い状態の名前。 */
export const STATE_SHORT_LABELS: Record<ConnectionState, string> = {
  disconnected: "未接続",
  initializing: "準備中",
  connecting: "接続待ち",
  reconnecting: "再接続中",
  connected: "接続中",
  crashed: "停止中",
};

export const MODE_LABELS: Record<ConnectionMode, string> = {
  reconnect: "切れても自動でつなぎ直します",
  pairing: "新しい Switch とのペアリングを待っています",
  stopped: "自動ではつなぎ直しません",
};

/** 失敗の説明。message は次に何をすればよいかで、detail はサーバーが返した理由 (英語のことがある)。 */
export interface ErrorDescription {
  message: string;
  detail: string | null;
}

/** 要求の失敗を、次に何をすればよいかが分かる文と、サーバーが返した理由に分ける。 */
export function describeError(cause: unknown, kind: RequestKind): ErrorDescription {
  if (!(cause instanceof ApiError)) {
    return { message: "操作に失敗しました。", detail: String(cause) };
  }
  return { message: headlineOf(cause, kind), detail: cause.detail };
}

/** 止めたかが分からない停止の後の案内。同じ値でもう一度止めると、結果が決まる。 */
export const STOP_UNCONFIRMED_HINT =
  "入力を止められたかが分かりません。もう一度「入力を止める」を押してください。";

/** 送った入力の結果と、読み上げに使うボタンの名前。 */
export const BUTTON_NAMES: Record<Button, string> = {
  a: "A",
  b: "B",
  x: "X",
  y: "Y",
  l: "L",
  r: "R",
  zl: "ZL",
  zr: "ZR",
  plus: "+",
  minus: "−",
  home: "HOME",
  capture: "キャプチャー",
  l3: "L スティックの押し込み",
  r3: "R スティックの押し込み",
  up: "十字 上",
  down: "十字 下",
  left: "十字 左",
  right: "十字 右",
};

/** 入力を受け付けない間に、次に何をすればよいか。接続していれば null。ボタンの名前は接続の設定の操作と揃える。 */
export function connectionHint(status: Status): string | null {
  switch (status.state) {
    case "connected":
      return null;
    case "connecting":
      return status.mode === "pairing"
        ? "Switch 2 で「コントローラー」→「持ちかた/順番を変える」を開くと、つながります。"
        : "Switch からの接続を待っています。Switch がスリープしていたら、本体の電源ボタンで起こしてください。";
    case "reconnecting":
    case "initializing":
      return "Switch につないでいます。少しお待ちください。";
    case "crashed":
      return "コントローラーが止まりました。自動で立て直します。直らないときは、接続の設定で「つなぎ直す」を押してください。";
    case "disconnected":
      if (status.mode === "pairing") {
        return "ペアリングの待ち受けを準備できていません。自動でやり直します。";
      }
      // 再接続の対象が無いと、「つなぎ直す」は断られ、API も自動ではつながない
      if (status.switch_address === null) {
        return "Switch とつながっていません。接続の設定で「新しい Switch とつなぐ」を押してください。";
      }
      return status.mode === "stopped"
        ? "接続を止めています。接続の設定で「つなぎ直す」を押してください。"
        : "Switch とつながっていません。自動でつなぎ直します。Switch がスリープしていたら、本体の電源ボタンで起こしてください。";
    default:
      return null;
  }
}
