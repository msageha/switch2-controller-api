import { type ReactNode, useState } from "react";

import { clearInput, type Status } from "@/api/client";
import { ConnectionPanel } from "@/components/ConnectionPanel";
import { ControllerPanel } from "@/components/ControllerPanel";
import { ErrorText } from "@/components/ErrorText";
import { InputToast } from "@/components/InputToast";
import { MacroPanel } from "@/components/MacroPanel";
import { Sheet } from "@/components/Sheet";
import { TopBar, type View } from "@/components/TopBar";
import { type ConnectionChange, useConnectionChange } from "@/components/useConnectionChange";
import { type InputQueue, useInputQueue } from "@/components/useInputQueue";
import { useMediaQuery } from "@/components/useMediaQuery";
import { useStatus } from "@/components/useStatus";
import { connectionHint, type ErrorDescription, STOP_UNCONFIRMED_HINT } from "@/lib/terms";

/** デスクトップ (64rem 以上) か、スマホなどの狭い画面か。 */
type Layout = "desktop" | "mobile";

/** 入力を受け付けない間に、次に何をすればよいかを、コントローラーと macro の上に出す。 */
function ConnectionHint({
  status,
  changing,
  stopUnconfirmed,
  onOpen,
}: {
  status: Status;
  /** 接続を変える操作を送っていて、変えた後の状態をまだ読んでいない。 */
  changing: boolean;
  /** 止めたかが分からない停止の値のままで、入力を受け付けていない。 */
  stopUnconfirmed: boolean;
  /** 押したときに接続の設定を開く。デスクトップでは設定を横に出しているので渡さない。 */
  onOpen: (() => void) | null;
}) {
  let hint = connectionHint(status);
  if (changing) {
    hint = "接続を変えています。しばらく待ってください。";
  } else if (stopUnconfirmed) {
    hint = STOP_UNCONFIRMED_HINT;
  }
  if (hint === null) {
    return null;
  }
  return (
    <div className="flex flex-wrap items-center justify-between gap-2 rounded-xl bg-amber-100 px-4 py-2.5 text-amber-950 text-sm dark:bg-amber-950 dark:text-amber-100">
      <p>{hint}</p>
      {onOpen !== null && (
        <button className="button" onClick={onOpen} type="button">
          接続の設定
        </button>
      )}
    </div>
  );
}

/** 接続の設定 (デスクトップだけ)・コントローラー・macro。スマホは view の一方だけを出す。 */
function Panels({
  layout,
  view,
  status,
  change,
  queue,
  failed,
  onOpenConnection,
}: {
  layout: Layout;
  view: View;
  /** 前に読めた状態。failed なら今もそうかは分からない。 */
  status: Status;
  /** 状態を読めていない (理由は Workspace が出す)。 */
  failed: boolean;
  change: ConnectionChange;
  queue: InputQueue;
  onOpenConnection: () => void;
}) {
  const mobile = layout === "mobile";
  const showController = !mobile || view === "controller";
  // 状態を読めない間は、接続しているかが分からないので受け付けない
  const stopUnconfirmed =
    queue.unconfirmedStopEpoch !== null && queue.unconfirmedStopEpoch === status.input_epoch;
  const acceptsInput =
    status.state === "connected" &&
    !change.changing &&
    !queue.stopping &&
    !stopUnconfirmed &&
    !failed;
  return (
    // スマホでは、コントローラーを画面の下に寄せて親指で届きやすくする
    <div
      className={`grid flex-1 gap-6 lg:grid-cols-[20rem_minmax(0,1fr)] lg:items-start ${mobile && showController ? "items-end" : "items-start"}`}
    >
      {!mobile && (
        <ConnectionPanel change={change} className="card" stale={failed} status={status} />
      )}
      <div className="flex min-w-0 flex-col gap-3">
        {/* 状態を読めないときは、前に読んだ状態から案内を出さない */}
        {!failed && (
          <ConnectionHint
            changing={change.changing}
            onOpen={mobile ? onOpenConnection : null}
            status={status}
            stopUnconfirmed={stopUnconfirmed}
          />
        )}
        <section
          aria-label="コントローラー"
          className={showController ? "flex flex-col gap-3" : "hidden"}
        >
          <p className="muted text-balance text-center [@media(max-height:30rem)]:hidden">
            押していた長さだけ、指を離したときに送ります。2 本の指で同時にも押せます。
            <br className="max-sm:hidden" />
            スティックは指でずらして倒し、動かさずに押すと押し込みです。
          </p>
          <fieldset className="min-w-0" disabled={!acceptsInput}>
            <legend className="sr-only">コントローラー</legend>
            <ControllerPanel enabled={acceptsInput} queue={queue} />
          </fieldset>
        </section>
        <section
          aria-label="マクロ"
          className={!mobile || view === "macro" ? "card mt-3" : "hidden"}
        >
          <fieldset className="min-w-0" disabled={!acceptsInput}>
            <legend className="sr-only">マクロ</legend>
            <MacroPanel queue={queue} />
          </fieldset>
        </section>
      </div>
    </div>
  );
}

/** 上のバーの下の本体。状態を読む前は場所を取っておき、読めなければその理由を出す。 */
function Workspace({
  status,
  error,
  children,
}: {
  status: Status | null;
  /** 状態を読めなかった理由。 */
  error: ErrorDescription | null;
  children: ReactNode;
}) {
  return (
    <main
      aria-busy={(status === null && error === null) || undefined}
      className="mx-auto flex w-full max-w-6xl flex-1 flex-col px-safe pt-3 pb-3 lg:pt-6"
    >
      {error !== null && (
        <p className="alert mb-3" role="alert">
          <ErrorText error={error} prefix="状態を読めません。" />
        </p>
      )}
      {status === null && error === null && (
        <div
          aria-hidden="true"
          className="h-80 rounded-[2.5rem] bg-slate-200 motion-safe:animate-pulse dark:bg-slate-800"
        />
      )}
      {children}
    </main>
  );
}

/**
 * 画面全体。デスクトップは接続の設定を横に出し、コントローラーと macro を並べる。スマホは、どちらか一方を出し、
 * 接続の設定は上のバーから開く (コントローラーを大きく出すため)。
 */
export function Dashboard() {
  const { status, readSequence, error, refresh, lastRequestedSequence, inputEpoch } = useStatus();
  const queue = useInputQueue(inputEpoch);
  const change = useConnectionChange({
    discard: queue.discard,
    readSequence,
    refresh,
    lastRequestedSequence,
  });
  const layout: Layout = useMediaQuery("(min-width: 64rem)") ? "desktop" : "mobile";
  const [view, setView] = useState<View>("controller");
  const [connectionOpen, setConnectionOpen] = useState(false);
  const openConnection = () => setConnectionOpen(true);
  const mobile = layout === "mobile";

  return (
    <div className="flex min-h-dvh flex-col">
      <TopBar
        failed={error !== null}
        onOpenConnection={mobile && status !== null ? openConnection : null}
        onStop={() => queue.stop("入力の停止", clearInput, refresh)}
        onViewChange={mobile ? setView : null}
        status={status}
        view={view}
      />
      <Workspace error={error} status={status}>
        {status !== null && (
          <Panels
            change={change}
            failed={error !== null}
            layout={layout}
            onOpenConnection={openConnection}
            queue={queue}
            status={status}
            view={view}
          />
        )}
      </Workspace>
      {/* 改変版の UI にも権利の表示を求める AGPL-3.0 の 5 条 d は、元の UI が 0 条の項目 (著作権・無保証・再配布の条件・全文の場所) を表示しているときだけ働く。 */}
      <footer className="muted mx-auto w-full max-w-6xl px-safe pb-[max(1rem,env(safe-area-inset-bottom))]">
        <p>
          © 2026 Mizuki Sango (msageha) ·{" "}
          <a className="underline" href="https://github.com/msageha/switch2-controller-api">
            ソースコード
          </a>
        </p>
        <p>
          無保証です。
          <a
            className="underline"
            href="https://github.com/msageha/switch2-controller-api/blob/main/LICENSE"
          >
            AGPL-3.0
          </a>{" "}
          の条件で再配布できます。
        </p>
      </footer>
      {mobile && (
        <Sheet onClose={() => setConnectionOpen(false)} open={connectionOpen} title="接続">
          {status !== null && (
            <ConnectionPanel change={change} stale={error !== null} status={status} />
          )}
        </Sheet>
      )}
      <InputToast queue={queue} />
    </div>
  );
}
