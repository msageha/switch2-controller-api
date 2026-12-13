import { useState } from "react";

import type { Status } from "@/api/client";
import type { InputQueue } from "@/components/useInputQueue";
import { describeError, type ErrorDescription } from "@/lib/terms";

export type ConnectionAction = "reconnect" | "pair" | "disconnect";

export interface ConnectionChange {
  /** 送っている最中の操作。 */
  pending: ConnectionAction | null;
  /** 直近の操作の失敗。次の操作を送ると消える。 */
  error: ErrorDescription | null;
  /** 変えた後の状態を読むまでは true。その間の表示は操作の前の接続のままなので、入力を受け付けない。 */
  changing: boolean;
  /** 操作を、それまでに押した入力の後に送り、状態を読み直す。送っている最中は何もしない。 */
  run: (action: ConnectionAction, request: () => Promise<Status>) => void;
}

/**
 * 接続を変える操作 (再接続・ペアリング・切断) の送信と、その結果。
 *
 * 結果は画面の配置 (サイドバー・シート) を切り替えても失われないよう、配置より上で持つ。操作を終えたときに最後に
 * 送っていた読み取りの連番を残し (操作を送っている間は Infinity)、それより後に送った要求で状態を読むまでは changing にする。
 */
export function useConnectionChange({
  runInOrder,
  discard,
  readSequence,
  refresh,
  lastRequestedSequence,
}: {
  runInOrder: InputQueue["runInOrder"];
  discard: InputQueue["discard"];
  readSequence: number;
  refresh: () => Promise<void>;
  lastRequestedSequence: () => number;
}): ConnectionChange {
  const [pending, setPending] = useState<ConnectionAction | null>(null);
  const [error, setError] = useState<ErrorDescription | null>(null);
  const [changedAfter, setChangedAfter] = useState<number | null>(null);

  const run = async (action: ConnectionAction, request: () => Promise<Status>) => {
    if (pending !== null) {
      return;
    }
    setPending(action);
    setError(null);
    setChangedAfter(Number.POSITIVE_INFINITY);
    try {
      // まだ送っていない入力は、変える前の接続に向けて押したものなので送らない (送っている最中のものの後に送る)
      discard();
      await runInOrder(request);
    } catch (cause) {
      setError(describeError(cause, "write"));
    } finally {
      // 失敗しても、途中まで進んだかは分からないので読み直す
      setChangedAfter(lastRequestedSequence());
      await refresh();
      setPending(null);
    }
  };

  return {
    pending,
    error,
    changing: changedAfter !== null && readSequence <= changedAfter,
    run: (action, request) => {
      run(action, request);
    },
  };
}
