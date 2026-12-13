import { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";

import { fetchStatus, type Status } from "@/api/client";
import { describeError, type ErrorDescription } from "@/lib/terms";

/** 状態の読み取りは API の中で完結し Switch へは送らないので、接続の変化がすぐ見えるよう短い間隔で読む。 */
const POLL_INTERVAL_MS = 2000;

export interface StatusState {
  status: Status | null;
  /** status を読んだ要求の連番。まだ読めていなければ 0。 */
  readSequence: number;
  /** 直近の読み取りの失敗。成功すると消える。失敗しても、前に読めた status は残す。 */
  error: ErrorDescription | null;
  /**
   * 読み直す。接続を変える操作と入力の停止の後に、待たずに新しい状態を出すために使う。読めた状態を返し、読めなければ
   * (新しい読み取りに打ち切られたときを含む) null。
   */
  refresh: () => Promise<Status | null>;
  /** 最後に送った読み取りの要求の連番。この値より大きい readSequence は、これより後に送った要求で読んだ状態。 */
  lastRequestedSequence: () => number;
  /** 画面に出している状態の input_epoch。 */
  inputEpoch: () => string | null;
}

/** 状態を、開いた時・一定の間隔・タブが見えるようになった時に読み直す。タブが隠れている間は読まない。 */
export function useStatus(): StatusState {
  const [status, setStatus] = useState<Status | null>(null);
  const [readSequence, setReadSequence] = useState(0);
  const [error, setError] = useState<ErrorDescription | null>(null);
  const inFlight = useRef<AbortController | null>(null);
  const requested = useRef(0);
  const inputEpoch = useRef<string | null>(null);

  // 新しい読み取りは前の読み取りを打ち切る。操作の後の状態を、操作の前に始めた読み取りの結果で上書きしないため。
  const refresh = useCallback(async (): Promise<Status | null> => {
    inFlight.current?.abort();
    const controller = new AbortController();
    inFlight.current = controller;
    requested.current += 1;
    const sequence = requested.current;
    try {
      const next = await fetchStatus(controller.signal);
      setStatus(next);
      setReadSequence(sequence);
      setError(null);
      return next;
    } catch (cause) {
      if (!controller.signal.aborted) {
        setError(describeError(cause, "read"));
      }
      return null;
    } finally {
      if (inFlight.current === controller) {
        inFlight.current = null;
      }
    }
  }, []);

  useEffect(() => {
    const poll = () => {
      if (!document.hidden && inFlight.current === null) {
        refresh();
      }
    };
    poll();
    const timer = window.setInterval(poll, POLL_INTERVAL_MS);
    document.addEventListener("visibilitychange", poll);
    return () => {
      window.clearInterval(timer);
      document.removeEventListener("visibilitychange", poll);
      inFlight.current?.abort();
    };
  }, [refresh]);

  // 画面に出している接続の値で入力を作るよう、描いた後に替える (読んでから描くまでの間に押した入力を、まだ出して
  // いない接続へ送らないため)。その間に作った入力は、古い値なので API が断る
  useLayoutEffect(() => {
    inputEpoch.current = status?.input_epoch ?? null;
  }, [status]);

  const lastRequestedSequence = useCallback(() => requested.current, []);
  const currentInputEpoch = useCallback(() => inputEpoch.current, []);

  return {
    status,
    readSequence,
    error,
    refresh,
    lastRequestedSequence,
    inputEpoch: currentInputEpoch,
  };
}
