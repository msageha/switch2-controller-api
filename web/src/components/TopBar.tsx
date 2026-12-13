import type { Status } from "@/api/client";
import { StateDot } from "@/components/ConnectionPanel";
import { STATE_LABELS, STATE_SHORT_LABELS } from "@/lib/terms";

/** 画面の上のバーの接続状態。スマホでは押すと接続の設定を開く。 */
function StatusPill({
  status,
  failed,
  onOpen,
}: {
  status: Status | null;
  /** 状態を読めていない。 */
  failed: boolean;
  /** 押したときに接続の設定を開く。デスクトップでは設定を横に出しているので渡さない。 */
  onOpen: (() => void) | null;
}) {
  let label = "読み込み中";
  if (failed) {
    // 前に読めた状態があっても、今もそうかは分からないので出さない
    label = "状態を読めません";
  } else if (status !== null) {
    label = STATE_SHORT_LABELS[status.state];
    if (status.player !== null) {
      label += ` · プレイヤー${status.player}`;
    }
  }
  const content = (
    <>
      {status === null || failed ? (
        <span
          aria-hidden="true"
          className={`size-3 shrink-0 rounded-full ${failed ? "bg-red-500" : "bg-slate-400"}`}
        />
      ) : (
        <StateDot state={status.state} />
      )}
      <span className="truncate whitespace-nowrap">{label}</span>
    </>
  );
  const className =
    "flex min-h-11 min-w-0 shrink items-center gap-2 rounded-full bg-white px-3.5 font-semibold text-sm shadow-sm dark:bg-slate-800";
  if (onOpen === null) {
    return <p className={className}>{content}</p>;
  }
  return (
    <button
      aria-haspopup="dialog"
      aria-label={`接続: ${label}。押すと接続の設定を開きます`}
      className={`${className} hover:bg-slate-50 dark:hover:bg-slate-700`}
      onClick={onOpen}
      type="button"
    >
      {content}
      <span aria-hidden="true" className="text-slate-500">
        ▾
      </span>
    </button>
  );
}

/** スマホで、コントローラーとマクロを切り替える。幅が足りなければ、バーの 2 段目に広げて置く。 */
function ViewSwitch({ view, onChange }: { view: View; onChange: (view: View) => void }) {
  const choices: readonly { value: View; label: string }[] = [
    { value: "controller", label: "コントローラー" },
    { value: "macro", label: "マクロ" },
  ];
  return (
    <div className="order-last mb-2 flex w-full rounded-full bg-slate-200 p-1 min-[30rem]:order-none min-[30rem]:mb-0 min-[30rem]:w-auto dark:bg-slate-800">
      {choices.map(({ value, label }) => (
        <button
          aria-pressed={view === value}
          className="min-h-10 flex-1 whitespace-nowrap rounded-full px-4 font-semibold text-slate-600 aria-pressed:bg-white aria-pressed:text-slate-900 aria-pressed:shadow-sm min-[30rem]:flex-none dark:text-slate-300 dark:aria-pressed:bg-slate-600 dark:aria-pressed:text-white"
          key={value}
          onClick={() => onChange(value)}
          type="button"
        >
          {label}
        </button>
      ))}
    </div>
  );
}

/** 画面の上に固定するバー。接続状態・表示の切り替え・入力の停止を、どこまでスクロールしても押せるようにする。 */
export function TopBar({
  status,
  failed,
  view,
  onViewChange,
  onOpenConnection,
  onStop,
}: {
  status: Status | null;
  /** 状態を読めていない。 */
  failed: boolean;
  view: View;
  /** コントローラーとマクロを切り替える。両方を並べるデスクトップでは渡さない。 */
  onViewChange: ((view: View) => void) | null;
  /** 接続の設定を開く。設定を横に出しているデスクトップと、状態を読む前は渡さない。 */
  onOpenConnection: (() => void) | null;
  onStop: () => void;
}) {
  return (
    <header className="sticky top-0 z-10 border-slate-200 border-b bg-slate-100/90 px-safe pt-[env(safe-area-inset-top)] backdrop-blur dark:border-slate-800 dark:bg-slate-950/90">
      <div className="mx-auto flex min-h-14 max-w-6xl flex-wrap items-center gap-x-3 gap-y-1">
        {/* 幅が足りるときだけ名前を出す。狭い画面では、操作に使う場所を優先する */}
        <h1 className="sr-only font-bold text-lg md:not-sr-only md:whitespace-nowrap">
          Switch 2 コントローラー
        </h1>
        <StatusPill failed={failed} onOpen={onOpenConnection} status={status} />
        {onViewChange !== null && <ViewSwitch onChange={onViewChange} view={view} />}
        <button
          aria-label="入力を止める"
          className="button ml-auto shrink-0"
          onClick={onStop}
          title="実行中と送るのを待っている入力を取り消し、押しているボタンを離します"
          type="button"
        >
          <span aria-hidden="true" className="size-2.5 rounded-xs bg-current" />
          {/* 狭い画面では、接続状態の文字を削らないよう短くする (読み上げは aria-label) */}
          <span className="md:hidden">止める</span>
          <span className="hidden md:inline">入力を止める</span>
        </button>
      </div>
      {/* 入力を送れるようになったかが、ほかの場所にフォーカスしていても伝わるよう、状態の変化だけを読み上げる */}
      <p className="sr-only" role="status">
        {status === null || failed ? "" : STATE_LABELS[status.state]}
      </p>
    </header>
  );
}

/** スマホで出すもの。コントローラーかマクロ。 */
export type View = "controller" | "macro";
