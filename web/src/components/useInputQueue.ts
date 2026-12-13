import { useCallback, useRef, useState } from "react";

import { ApiError, type Status } from "@/api/client";
import { describeError, type ErrorDescription } from "@/lib/terms";

const HTTP_CONFLICT = 409;

export interface InputFailure {
  /** 送った入力の名前 (例: 「A」「左スティック ↑」)。 */
  label: string;
  reason: ErrorDescription;
}

/** 入力を作った (押し始めた) ときの状態。送る前に、その後に入力を捨てたか、input_epoch が変わったかを比べる。 */
export interface InputStamp {
  generation: number;
  inputEpoch: string | null;
}

export interface InputQueue {
  /** 直近に受け付けられた入力の名前。受け付けるたびに新しいオブジェクトにする (同じ名前が続いても、新しく受け付けたと分かるように)。 */
  accepted: { label: string } | null;
  /** 直近の失敗。後の入力が受け付けられても、dismiss するまで残す。 */
  failure: InputFailure | null;
  /** 送るのを待っている入力の数 (送っている最中のものと、入力の停止を含む)。 */
  waiting: number;
  /** 入力を止めていて、止めた後の input_epoch をまだ読んでいない。その間は入力を作らない。 */
  stopping: boolean;
  /**
   * 止めたかが分からない停止を送ったときの input_epoch。この値の間は、後から止められうるので入力を作らない
   * (もう一度止めるか、input_epoch が変われば外れる)。
   */
  unconfirmedStopEpoch: string | null;
  /** 今の状態。入力を作ったときに取り、send に渡す。 */
  stamp: () => InputStamp;
  /**
   * stamp を取った後に、まだ送っていない入力を捨てたか、input_epoch が変わった (止めた・接続が変わった)。
   * 止めたかが分からない停止の値で作った入力も含む。
   */
  isStale: (stamp: InputStamp) => boolean;
  /**
   * 入力を列の最後に積む。stamp が古くなっていれば、送らずに捨てる。action には stamp の input_epoch を渡す。
   * 送り終えるか、捨てたら resolve する。
   */
  send: (
    label: string,
    stamp: InputStamp,
    action: (inputEpoch: string) => Promise<void>,
  ) => Promise<void>;
  /**
   * まだ送っていない入力を捨て、今の input_epoch を条件に入力を止め (clear)、状態を読み直す (reread)。送っている最中の
   * 入力を待たない (止めた後に API に届いても、input_epoch が変わっているので API が断る)。止めている間の 2 回目は
   * 何もしない。
   */
  stop: (
    label: string,
    clear: (inputEpoch: string) => Promise<void>,
    reread: () => Promise<Status | null>,
  ) => Promise<void>;
  /** 入力以外の要求 (接続を変える操作) を、それまでに積んだ入力の後に送る。結果と失敗は呼び出し元に返す。 */
  runInOrder: <T>(request: () => Promise<T>) => Promise<T>;
  /** まだ送っていない入力を捨てる。送っている最中の入力は止められない。 */
  discard: () => void;
  dismissFailure: () => void;
}

/**
 * 入力を、押した順に 1 件ずつ API へ送る。並べて送ると、ブラウザが別々の接続で送って届く順が入れ替わり、
 * API が入力の列に積む順 (Switch に届く順) が押した順と食い違う。
 *
 * currentInputEpoch は画面に出している状態の input_epoch。
 */
export function useInputQueue(currentInputEpoch: () => string | null): InputQueue {
  const [accepted, setAccepted] = useState<InputQueue["accepted"]>(null);
  const [failure, setFailure] = useState<InputFailure | null>(null);
  const [waiting, setWaiting] = useState(0);
  const [stopping, setStopping] = useState(false);
  // 描画を待たずに、止めている間の 2 回目を断るため
  const stopInFlight = useRef<boolean>(false);
  const [unconfirmedStopEpoch, setUnconfirmedStopEpoch] = useState<string | null>(null);
  // 描画を待たずに比べるため
  const unconfirmedStop = useRef<string | null>(null);
  const tail = useRef<Promise<unknown>>(Promise.resolve());
  // まだ送っていない入力を捨てるたびに進める。入力を作った時と送る時で違えば、その入力は捨てられている。
  const generation = useRef(0);

  const discard = useCallback(() => {
    generation.current += 1;
  }, []);

  const stamp = useCallback(
    (): InputStamp => ({ generation: generation.current, inputEpoch: currentInputEpoch() }),
    [currentInputEpoch],
  );

  const isStale = useCallback(
    (stamped: InputStamp) =>
      stamped.generation !== generation.current ||
      stamped.inputEpoch !== currentInputEpoch() ||
      stamped.inputEpoch === unconfirmedStop.current,
    [currentInputEpoch],
  );

  const markUnconfirmedStop = useCallback((inputEpoch: string | null) => {
    unconfirmedStop.current = inputEpoch;
    setUnconfirmedStopEpoch(inputEpoch);
  }, []);

  const runInOrder = useCallback(<T>(request: () => Promise<T>): Promise<T> => {
    const result = tail.current.then(request);
    // 失敗しても、後に積んだ要求は送る
    tail.current = result.catch(() => undefined);
    return result;
  }, []);

  const fail = useCallback(
    (label: string, stamped: InputStamp, cause: unknown) => {
      if (cause instanceof ApiError) {
        // 止めたか接続が変わったことを、送った後に知った。この画面の操作の結果なので、失敗として出さない
        if (cause.status === HTTP_CONFLICT && isStale(stamped)) {
          return;
        }
        // API が受け付けたかが分からない。続けて送ると、受け付けていた場合に後の入力が先に積まれうるので、
        // この入力より前に作った入力を捨てる (後で作った入力は、この失敗を見た後に押したものなので送る)。
        // input_epoch が変わった後の入力は、この入力を API が後から受け付けても入れ替わらないので捨てない
        if (cause.outcomeUnknown && stamped.inputEpoch === currentInputEpoch()) {
          discard();
        }
      }
      setFailure({ label, reason: describeError(cause, "write") });
    },
    [isStale, discard, currentInputEpoch],
  );

  const send = useCallback(
    (label: string, stamped: InputStamp, action: (inputEpoch: string) => Promise<void>) => {
      setWaiting((count) => count + 1);
      return runInOrder(async () => {
        try {
          if (stamped.inputEpoch === null || isStale(stamped)) {
            return;
          }
          await action(stamped.inputEpoch);
          // 送った後に止めたなら、止めたことの表示を残す
          if (!isStale(stamped)) {
            setAccepted({ label });
          }
        } catch (cause) {
          fail(label, stamped, cause);
        } finally {
          setWaiting((count) => count - 1);
        }
      });
    },
    [runInOrder, isStale, fail],
  );

  const stop = useCallback(
    async (
      label: string,
      clear: (inputEpoch: string) => Promise<void>,
      reread: () => Promise<Status | null>,
    ) => {
      if (stopInFlight.current) {
        return;
      }
      stopInFlight.current = true;
      discard();
      setStopping(true);
      setWaiting((count) => count + 1);
      let target = currentInputEpoch();
      // 接続していなければ (null)、積んだ入力は API が切断のときに捨てているので送らない
      const clearIfConnected = async () => {
        if (target === null) {
          return false;
        }
        await clear(target);
        return true;
      };
      try {
        let cleared: boolean;
        try {
          cleared = await clearIfConnected();
        } catch (cause) {
          // 読んだ後に値が変わっていた (別の client が止めた・接続が変わった)。読み直した値でもう 1 回だけ止める
          if (!(cause instanceof ApiError && cause.status === HTTP_CONFLICT)) {
            throw cause;
          }
          target = (await reread())?.input_epoch ?? null;
          cleared = await clearIfConnected();
        }
        markUnconfirmedStop(null);
        if (cleared) {
          setAccepted({ label });
        }
      } catch (cause) {
        if (cause instanceof ApiError && cause.outcomeUnknown) {
          // 同じ値でもう一度止めれば結果が決まる。それまで、この値で入力を作らない
          markUnconfirmedStop(target);
        } else {
          setFailure({ label, reason: describeError(cause, "write") });
        }
      } finally {
        await reread();
        stopInFlight.current = false;
        setStopping(false);
        setWaiting((count) => count - 1);
      }
    },
    [discard, currentInputEpoch, markUnconfirmedStop],
  );

  const dismissFailure = useCallback(() => setFailure(null), []);

  return {
    accepted,
    failure,
    waiting,
    stopping,
    unconfirmedStopEpoch,
    stamp,
    isStale,
    send,
    stop,
    runInOrder,
    discard,
    dismissFailure,
  };
}
