import { useEffect, useState } from "react";

import { ErrorText } from "@/components/ErrorText";
import { Spinner } from "@/components/Spinner";
import type { InputQueue } from "@/components/useInputQueue";

/** 受け付けたことを出しておく時間。続けて押す邪魔にならないよう、すぐ消す。 */
const ACCEPTED_TOAST_MS = 2000;

/**
 * 送った入力の結果を、画面の下に重ねて出す。コントローラーの位置をずらさないため。
 * 入力は Switch に届いたかを知る手段が無いので、API が受け付けたことだけを伝える。失敗は閉じるまで残す。
 */
export function InputToast({ queue }: { queue: InputQueue }) {
  const { accepted, failure, waiting, dismissFailure } = queue;
  const [showAccepted, setShowAccepted] = useState(false);

  useEffect(() => {
    if (accepted === null) {
      return;
    }
    setShowAccepted(true);
    const timer = window.setTimeout(() => setShowAccepted(false), ACCEPTED_TOAST_MS);
    return () => window.clearTimeout(timer);
  }, [accepted]);

  let message = "";
  if (waiting > 0) {
    message = `送っています (${waiting} 件)`;
  } else if (showAccepted && accepted !== null) {
    message = `${accepted.label} を送りました`;
  }
  return (
    <div className="pointer-events-none fixed inset-x-0 bottom-0 z-20 flex flex-col items-center gap-2 px-safe pb-[max(1rem,env(safe-area-inset-bottom))]">
      {failure !== null && (
        <div
          className="alert pointer-events-auto flex w-full max-w-lg items-start justify-between gap-3 shadow-lg"
          role="alert"
        >
          <p>
            <ErrorText error={failure.reason} prefix={`${failure.label}: `} />
          </p>
          <button className="shrink-0 underline" onClick={dismissFailure} type="button">
            閉じる
          </button>
        </div>
      )}
      <p
        className={`flex items-center gap-2 rounded-full bg-slate-900/85 px-4 py-1.5 text-sm text-white shadow-lg transition-opacity dark:bg-slate-700/90 ${message === "" ? "opacity-0" : "opacity-100"}`}
        role="status"
      >
        {waiting > 0 && <Spinner />}
        {message}
      </p>
    </div>
  );
}
