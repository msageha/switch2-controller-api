import { useCallback, useRef, useState } from "react";

import { ApiError } from "@/api/client";
import { describeError, type ErrorDescription } from "@/lib/terms";

export interface InputFailure {
  /** 送った入力の名前 (例: 「A」「左スティック ↑」)。 */
  label: string;
  reason: ErrorDescription;
}

export interface InputQueue {
  /** 直近に受け付けられた入力の名前。受け付けるたびに新しいオブジェクトにする (同じ名前が続いても、新しく受け付けたと分かるように)。 */
  accepted: { label: string } | null;
  /** 直近の失敗。後の入力が受け付けられても、dismiss するまで残す。 */
  failure: InputFailure | null;
  /** 送るのを待っている入力の数 (送っている最中のものを含む)。 */
  waiting: number;
  /** 入力を列の最後に積む。送り終えるか、捨てられたら resolve する。 */
  send: (label: string, action: () => Promise<void>) => Promise<void>;
  /** まだ送っていない入力を捨て、action (入力の停止) をすぐに送り、送っている最中の入力の後にもう一度送る。 */
  stop: (label: string, action: () => Promise<void>) => Promise<void>;
  /**
   * 入力以外の要求 (接続を変える操作) を、それまでに積んだ入力の後に送る。結果と失敗は呼び出し元に返す。
   * 送っている最中の入力を追い越すと、前の接続に向けて押した入力が新しい接続で実行される。
   */
  runInOrder: <T>(request: () => Promise<T>) => Promise<T>;
  /** まだ送っていない入力を捨てる。送っている最中の入力は止められない。 */
  discard: () => void;
  /**
   * 入力を捨てた回数 (止める・接続の変化・応答の分からない失敗で増える)。押し始めたときと離したときで違えば、
   * その間に捨てたので、押していた入力も送らない。
   */
  epoch: () => number;
  dismissFailure: () => void;
}

/**
 * 入力を、押した順に 1 件ずつ API へ送る。並べて送ると、ブラウザが別々の接続で送って届く順が入れ替わり、
 * API が入力の列に積む順 (Switch に届く順) が押した順と食い違う。
 */
export function useInputQueue(): InputQueue {
  const [accepted, setAccepted] = useState<InputQueue["accepted"]>(null);
  const [failure, setFailure] = useState<InputFailure | null>(null);
  const [waiting, setWaiting] = useState(0);
  const tail = useRef<Promise<unknown>>(Promise.resolve());
  // discard のたびに進める。積んだ時と送る時で違えば、その入力は捨てられている。
  const generation = useRef(0);

  const discard = useCallback(() => {
    generation.current += 1;
  }, []);

  const runInOrder = useCallback(<T>(request: () => Promise<T>): Promise<T> => {
    const result = tail.current.then(request);
    // 失敗しても、後に積んだ要求は送る
    tail.current = result.catch(() => undefined);
    return result;
  }, []);

  const enqueue = useCallback(
    (label: string, action: () => Promise<void>, { discardable }: { discardable: boolean }) => {
      const queuedIn = generation.current;
      setWaiting((count) => count + 1);
      return runInOrder(async () => {
        try {
          if (discardable && queuedIn !== generation.current) {
            return;
          }
          await action();
          setAccepted({ label });
        } catch (cause) {
          // API が受け付けたかが分からない。続けて送ると、受け付けていた場合に後の入力が先に積まれうるので、
          // この入力と一緒に積んだ入力を捨てる (捨てた後に積み直した入力は、その後に押したものなので送る)
          if (
            cause instanceof ApiError &&
            cause.outcomeUnknown &&
            queuedIn === generation.current
          ) {
            generation.current += 1;
          }
          setFailure({ label, reason: describeError(cause, "write") });
        } finally {
          setWaiting((count) => count - 1);
        }
      });
    },
    [runInOrder],
  );

  const send = useCallback(
    (label: string, action: () => Promise<void>) => enqueue(label, action, { discardable: true }),
    [enqueue],
  );

  // 止める要求は、後で discard されても捨てない
  // すぐに送って実行中の入力を止め、送っている最中の入力の後にもう一度送る。送っている最中の入力の応答が遅れても
  // 止めるのを待たせず、その入力が止めた後に受け付けられても止める。2 回目は 1 回目の応答も待ってから送る
  // (1 回目の処理が遅れると、止めた後に押した入力を後から消すため)
  const stop = useCallback(
    (label: string, action: () => Promise<void>) => {
      discard();
      const immediate = action().catch(() => undefined);
      return enqueue(
        label,
        async () => {
          await immediate;
          await action();
        },
        { discardable: false },
      );
    },
    [discard, enqueue],
  );

  const dismissFailure = useCallback(() => setFailure(null), []);
  const epoch = useCallback(() => generation.current, []);

  return { accepted, failure, waiting, send, stop, runInOrder, discard, epoch, dismissFailure };
}
