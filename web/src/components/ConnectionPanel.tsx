import { type ReactNode, useId, useState } from "react";

import { disconnect, pair, reconnect, type Status } from "@/api/client";
import { ConfirmDialog } from "@/components/ConfirmDialog";
import { ErrorText } from "@/components/ErrorText";
import { Spinner } from "@/components/Spinner";
import type { ConnectionAction, ConnectionChange } from "@/components/useConnectionChange";
import { MODE_LABELS, STATE_LABELS } from "@/lib/terms";

const ADDRESS_PATTERN = "[0-9A-Fa-f]{2}(:[0-9A-Fa-f]{2}){5}";

const STATE_DOTS: Record<Status["state"], string> = {
  disconnected: "bg-slate-400",
  initializing: "bg-amber-500 motion-safe:animate-pulse",
  connecting: "bg-amber-500 motion-safe:animate-pulse",
  reconnecting: "bg-amber-500 motion-safe:animate-pulse",
  connected: "bg-emerald-500",
  crashed: "bg-red-500",
};

function yesNo(value: boolean | null): string {
  if (value === null) {
    return "不明";
  }
  return value ? "はい" : "いいえ";
}

function Row({ term, children }: { term: string; children: ReactNode }) {
  return (
    <div className="flex justify-between gap-4 border-slate-200 border-b py-1.5 last:border-b-0 dark:border-slate-800">
      <dt className="text-slate-600 dark:text-slate-300">{term}</dt>
      <dd className="min-w-0 break-all text-right">{children}</dd>
    </div>
  );
}

/** 接続を変える操作のボタンと、その説明。 */
function ActionRow({
  label,
  description,
  primary = false,
  pending,
  disabled,
  onClick,
}: {
  label: string;
  description: string;
  /** 今いちばん押すべき操作 (つながっていないときの「つなぎ直す」) なら true で目立たせる。 */
  primary?: boolean;
  pending: boolean;
  disabled: boolean;
  onClick: () => void;
}) {
  return (
    <li>
      <button
        className={`flex w-full items-center gap-3 rounded-xl border px-4 py-3 text-left transition-colors disabled:cursor-not-allowed disabled:opacity-50 ${primary ? "border-sky-700 bg-sky-700 text-white hover:enabled:bg-sky-800 dark:border-sky-600" : "border-slate-300 bg-white hover:enabled:bg-slate-50 dark:border-slate-700 dark:bg-slate-800 dark:hover:enabled:bg-slate-700"}`}
        disabled={disabled}
        onClick={onClick}
        type="button"
      >
        <span className="flex min-w-0 flex-1 flex-col">
          <span className="font-semibold">{label}</span>
          <span
            className={`text-sm ${primary ? "text-sky-100" : "text-slate-600 dark:text-slate-300"}`}
          >
            {description}
          </span>
        </span>
        {pending ? <Spinner className="size-5" /> : null}
      </button>
    </li>
  );
}

/** 接続の状態と、接続を変える操作 (つなぎ直す・ペアリング・接続を切る)。 */
export function ConnectionPanel({
  status,
  stale,
  change,
  className = "",
}: {
  status: Status;
  /** 今の状態を読めず、status は最後に読めたもの。 */
  stale: boolean;
  /** 接続を変える操作の、送っている最中の操作と直近の失敗と、送る関数。 */
  change: ConnectionChange;
  /** 置く場所での見た目 (サイドバーでは card)。 */
  className?: string;
}) {
  const { pending, error } = change;
  const [confirming, setConfirming] = useState<"pair" | "disconnect" | null>(null);
  const [address, setAddress] = useState("");
  const addressId = useId();

  const run = (action: ConnectionAction, request: () => Promise<void>) => {
    setConfirming(null);
    change.run(action, request);
  };

  const busy = pending !== null;
  const { bluetooth } = status;
  return (
    <section aria-label="接続" className={`flex flex-col gap-4 ${className}`}>
      <div className="flex items-start gap-3">
        <span className="mt-2.5 flex">
          <StateDot state={status.state} />
        </span>
        <div className="min-w-0">
          <p className="font-bold text-xl">{STATE_LABELS[status.state]}</p>
          <p className="muted">
            {status.player !== null && `プレイヤー ${status.player} ・ `}
            {MODE_LABELS[status.mode]}
          </p>
        </div>
      </div>
      {/* 読めない理由は画面の上に出すので、ここでは読み上げを重ねない */}
      {stale ? <p className="alert">今の状態を読めません。表示は最後に読めた状態です。</p> : null}
      {status.error !== null && (
        <p className="alert" role="alert">
          <ErrorText
            error={{ message: "前回の接続はうまくいきませんでした。", detail: status.error }}
          />
        </p>
      )}
      <ul className="flex flex-col gap-2">
        <ActionRow
          description="前につないだ Switch に、もう一度つなぎます。"
          disabled={busy}
          label="つなぎ直す"
          onClick={() => run("reconnect", () => reconnect(null))}
          pending={pending === "reconnect"}
          primary={status.state !== "connected"}
        />
        <ActionRow
          description="初めての Switch や、別の Switch とつなぎます。"
          disabled={busy}
          label="新しい Switch とつなぐ"
          onClick={() => setConfirming("pair")}
          pending={pending === "pair"}
        />
        <ActionRow
          description="Switch との接続を切ります。"
          disabled={busy}
          label="接続を切る"
          onClick={() => setConfirming("disconnect")}
          pending={pending === "disconnect"}
        />
      </ul>
      {error !== null && (
        <p className="alert" role="alert">
          <ErrorText error={error} />
        </p>
      )}
      <details className="text-sm">
        <summary className="cursor-pointer font-semibold">詳しい情報</summary>
        <dl className="mt-2">
          <Row term="つなぐ Switch のアドレス">{status.switch_address ?? "まだありません"}</Row>
          <Row term="送るのを待っている入力">{status.pending_input_seconds.toFixed(1)} 秒分</Row>
          {bluetooth === null ? (
            <Row term="Bluetooth">状態を読めません</Row>
          ) : (
            <>
              <Row term="この機器の Bluetooth アドレス">{bluetooth.adapter_address ?? "なし"}</Row>
              <Row term="ペアリング済み">{yesNo(bluetooth.switch_paired)}</Row>
              <Row term="こちらからつなぎ直せる (link key)">{yesNo(bluetooth.switch_bonded)}</Row>
            </>
          )}
        </dl>
        <form
          className="mt-3 flex flex-col gap-2"
          onSubmit={(event) => {
            event.preventDefault();
            run("reconnect", () => reconnect(address.trim()));
          }}
        >
          <label className="font-semibold" htmlFor={addressId}>
            アドレスを指定してつなぎ直す
          </label>
          <div className="flex gap-2">
            <input
              autoComplete="off"
              className="field min-w-0 flex-1 font-mono"
              id={addressId}
              onChange={(event) => setAddress(event.target.value)}
              pattern={ADDRESS_PATTERN}
              placeholder="12:34:56:78:9A:BC"
              required={true}
              spellCheck={false}
              title="2 桁の 16 進数を : で 6 つつないだ形 (例: 12:34:56:78:9A:BC)"
              value={address}
            />
            <button className="button" disabled={busy} type="submit">
              つなぎ直す
            </button>
          </div>
        </form>
      </details>
      <ConfirmDialog
        confirmLabel="ペアリングを始める"
        onCancel={() => setConfirming(null)}
        onConfirm={() => run("pair", pair)}
        open={confirming === "pair"}
        title="新しい Switch とつなぎますか？"
      >
        <p>今の接続を切って、新しい Switch からの接続を待ちます (ペアリング)。</p>
        <p>
          Switch 2
          で「コントローラー」→「持ちかた/順番を変える」を開くと、つながります。つながったら A を 1
          回押して、その画面を閉じます。
        </p>
        <p>
          待っている間は、近くの機器からの接続を自動で受け入れ、最初につないだ機器とつながります。やめるときは「接続を切る」を押します。
        </p>
      </ConfirmDialog>
      <ConfirmDialog
        confirmLabel="接続を切る"
        onCancel={() => setConfirming(null)}
        onConfirm={() => run("disconnect", disconnect)}
        open={confirming === "disconnect"}
        title="接続を切りますか？"
      >
        <p>Switch との接続を切ります。「つなぎ直す」を押すまで、自動ではつなぎ直しません。</p>
        <p>送るのを待っている入力は取り消します。つないでいた Switch は覚えたままです。</p>
      </ConfirmDialog>
    </section>
  );
}

/** 接続の状態を色で示す点。つながる途中は点滅させる。 */
export function StateDot({ state }: { state: Status["state"] }) {
  return (
    <span aria-hidden="true" className={`size-3 shrink-0 rounded-full ${STATE_DOTS[state]}`} />
  );
}
