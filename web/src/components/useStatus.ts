import { useCallback, useEffect, useRef, useState } from "react";

import { fetchStatus, type Status } from "@/api/client";
import { describeError, type ErrorDescription } from "@/lib/terms";

/** 状態の読み取りは API の中で完結し Switch へは送らないので、接続の変化がすぐ見えるよう短い間隔で読む。 */
const POLL_INTERVAL_MS = 2000;

function connectionOf(status: Status): string {
  return `${status.state} ${status.switch_address ?? ""}`;
}

export interface StatusState {
  status: Status | null;
  /** status を読んだ要求の連番。まだ読めていなければ 0。 */
  readSequence: number;
  /** 直近の読み取りの失敗。成功すると消える。失敗しても、前に読めた status は残す。 */
  error: ErrorDescription | null;
  /** 読み直す。接続を変える操作の後に、待たずに新しい状態を出すために使う。 */
  refresh: () => Promise<void>;
  /** 最後に送った読み取りの要求の連番。この値より大きい readSequence は、これより後に送った要求で読んだ状態。 */
  lastRequestedSequence: () => number;
}

/**
 * 状態を、開いた時・一定の間隔・タブが見えるようになった時に読み直す。タブが隠れている間は読まない。
 *
 * 読んだ接続 (state と接続先) が前に読んだものと変わったか、読めなかった (変わったかもしれない) ときは、表示を変える前に
 * onConnectionChange を呼ぶ。
 */
export function useStatus(onConnectionChange: () => void): StatusState {
  const [status, setStatus] = useState<Status | null>(null);
  const [readSequence, setReadSequence] = useState(0);
  const [error, setError] = useState<ErrorDescription | null>(null);
  const inFlight = useRef<AbortController | null>(null);
  const requested = useRef(0);
  const connection = useRef<string | null>(null);

  // 新しい読み取りは前の読み取りを打ち切る。操作の後の状態を、操作の前に始めた読み取りの結果で上書きしないため。
  const refresh = useCallback(async () => {
    inFlight.current?.abort();
    const controller = new AbortController();
    inFlight.current = controller;
    requested.current += 1;
    const sequence = requested.current;
    try {
      const next = await fetchStatus(controller.signal);
      // 前の接続に向けて押した入力が、次に送られる前に捨てられるよう、描画を待たずにここで知らせる
      if (connection.current !== null && connection.current !== connectionOf(next)) {
        onConnectionChange();
      }
      connection.current = connectionOf(next);
      setStatus(next);
      setReadSequence(sequence);
      setError(null);
    } catch (cause) {
      if (!controller.signal.aborted) {
        // 読めない間に別の client が接続を変えたかもしれないので、前の接続に向けて押した入力を送らない
        onConnectionChange();
        connection.current = null;
        setError(describeError(cause, "read"));
      }
    } finally {
      if (inFlight.current === controller) {
        inFlight.current = null;
      }
    }
  }, [onConnectionChange]);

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

  const lastRequestedSequence = useCallback(() => requested.current, []);

  return { status, readSequence, error, refresh, lastRequestedSequence };
}
