import { useCallback, useRef, useState } from "react";

import { ApiError, type Status } from "@/api/client";
import { describeError, type ErrorDescription } from "@/lib/terms";

const HTTP_CONFLICT = 409;

/**
 * target を条件に入力を止める。読んだ後に値が変わっていた (409。別の client が止めた・接続が変わった) ときは、押した人は
 * 今の入力を止めたいので、読み直した値でもう 1 回だけ止める。
 *
 * retrying (止めたかが分からなかった停止を同じ値で送り直した) なら、409 は、前の停止か別の client の停止が処理済みか、
 * 切断で API が入力を捨てたことを示すので、止め直さない (止め直すと、その後に作られた入力まで消す)。
 *
 * @throws ApiError 止められなかった。409 の後に状態を読み直せなければ、その 409
 */
async function clearLatest(
  target: string,
  {
    retrying,
    clear,
    reread,
  }: {
    retrying: boolean;
    clear: (inputEpoch: string) => Promise<void>;
    reread: () => Promise<Status | null>;
  },
): Promise<void> {
  try {
    await clear(target);
  } catch (cause) {
    if (!(cause instanceof ApiError && cause.status === HTTP_CONFLICT)) {
      throw cause;
    }
    if (retrying) {
      return;
    }
    const latest = await reread();
    if (latest === null) {
      throw cause;
    }
    if (latest.input_epoch !== null) {
      await clear(latest.input_epoch);
    }
  }
}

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
  // 送る列の最後と、その列の入力の input_epoch。入力の順は同じ input_epoch の中でだけ守る。画面が新しい値を読んだ
  // 時には API も変わっているので、前の値の入力が後から届いても断られ、待つ必要が無い
  const tail = useRef<{ inputEpoch: string | null; last: Promise<void> }>({
    inputEpoch: null,
    last: Promise.resolve(),
  });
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

  const fail = useCallback(
    (label: string, stamped: InputStamp, cause: unknown) => {
      // 入力を作った後に止めたか接続が変わり、画面はそれを既に出している。その後の入力の失敗を、前の値の入力の
      // 失敗で上書きしない
      if (stamped.inputEpoch !== currentInputEpoch()) {
        return;
      }
      if (cause instanceof ApiError) {
        // 送った後に、この画面が入力を捨てた (止めた・接続を変えた) ので、失敗として出さない
        if (cause.status === HTTP_CONFLICT && isStale(stamped)) {
          return;
        }
        // API が受け付けたかが分からない。続けて送ると、受け付けていた場合に後の入力が先に積まれうるので、
        // 失敗を知るまでに作った入力を捨てる (この後に作る入力は、この失敗を見た後に押したものなので送る)
        if (cause.outcomeUnknown) {
          discard();
        }
      }
      setFailure({ label, reason: describeError(cause, "write") });
    },
    [isStale, discard, currentInputEpoch],
  );

  const send = useCallback(
    async (label: string, stamped: InputStamp, action: (inputEpoch: string) => Promise<void>) => {
      // 古くなった入力は、列を作り直す前に捨てる (作り直すと、今の値の入力どうしの順を守れない)
      const { inputEpoch } = stamped;
      if (inputEpoch === null || isStale(stamped)) {
        return;
      }
      if (tail.current.inputEpoch !== inputEpoch) {
        tail.current = { inputEpoch, last: Promise.resolve() };
      }
      setWaiting((count) => count + 1);
      // 中で失敗を受け止めるので reject しない。後の入力を送るかは、送る前にその入力の stamp で決める
      const sent = tail.current.last.then(async () => {
        try {
          // 待っている間に古くなっていれば送らない
          if (isStale(stamped)) {
            return;
          }
          await action(inputEpoch);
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
      tail.current.last = sent;
      await sent;
    },
    [isStale, fail],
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
      // 画面が未接続のままでも、その後に接続して入力を送っていることがあるので、読み直して確かめる
      const target = currentInputEpoch() ?? (await reread())?.input_epoch ?? null;
      // 最後に止めようとした値
      let attempted = target;
      const clearAt = (inputEpoch: string) => {
        attempted = inputEpoch;
        return clear(inputEpoch);
      };
      try {
        // 接続していなければ (null)、積んだ入力は API が切断のときに捨てているので送らない。読めなかったときも送れない
        if (target !== null) {
          await clearLatest(target, {
            retrying: target === unconfirmedStop.current,
            clear: clearAt,
            reread,
          });
          setAccepted({ label });
        }
        markUnconfirmedStop(null);
      } catch (cause) {
        if (cause instanceof ApiError && cause.outcomeUnknown) {
          // 同じ値でもう一度止めれば結果が決まる。それまで、この値で入力を作らない
          markUnconfirmedStop(attempted);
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
    discard,
    dismissFailure,
  };
}
