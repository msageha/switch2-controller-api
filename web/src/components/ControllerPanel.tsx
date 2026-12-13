import type { ReactNode } from "react";

import type { Button } from "@/api/client";
import { AnalogStick } from "@/components/AnalogStick";
import { type PressBinding, usePressChord } from "@/components/usePressChord";
import { BUTTON_NAMES } from "@/lib/terms";

type Send = (label: string, action: () => Promise<void>) => Promise<void>;

type Bind = (button: Button) => PressBinding;

// Tailwind がクラス名を見つけられるよう、大きさは完全な文字列で書く。
const FACE = "size-(--u) text-[calc(var(--u)*0.4)]";
// 画面が低くて --u が小さいときも、指で押し分けられる大きさ (24px) と間隔は保つ
const SMALL = "size-[max(calc(var(--u)*0.8),1.5rem)] text-[calc(var(--u)*0.36)]";
const SHOULDER_BACK = "h-[calc(var(--u)*0.85)] w-[calc(var(--u)*2)] text-[calc(var(--u)*0.36)]";
const SHOULDER_FRONT = "h-[calc(var(--u)*0.85)] w-[calc(var(--u)*2.5)] text-[calc(var(--u)*0.36)]";
const CENTER = "flex gap-[max(calc(var(--u)*0.1),0.5rem)] self-start @[36rem]:col-start-4";

/** Pro Controller の HOME ボタンの家の絵。 */
function HomeIcon() {
  return (
    <svg aria-hidden="true" className="size-[55%]" fill="currentColor" viewBox="0 0 24 24">
      <path d="M12 3 2 11.5h3V21h5.5v-6h3v6H19v-9.5h3z" />
    </svg>
  );
}

/** Pro Controller のキャプチャーボタンの、四角に丸の絵。 */
function CaptureIcon() {
  return (
    <svg aria-hidden="true" className="size-[55%]" fill="none" viewBox="0 0 24 24">
      <rect height="18" rx="3" stroke="currentColor" strokeWidth="2.5" width="18" x="3" y="3" />
      <circle cx="12" cy="12" fill="currentColor" r="4" />
    </svg>
  );
}

function PadButton({
  button,
  label = BUTTON_NAMES[button],
  bind,
  className,
}: {
  button: Button;
  /** ボタンに書く文字や絵。名前と違うときだけ渡す (名前は読み上げとツールチップに使う)。 */
  label?: ReactNode;
  bind: Bind;
  /** 大きさと形。 */
  className: string;
}) {
  const name = BUTTON_NAMES[button];
  const showsName = label === name;
  return (
    <button
      aria-label={showsName ? undefined : name}
      className={`pad-button ${className}`}
      title={showsName ? undefined : name}
      type="button"
      {...bind(button)}
    >
      {label}
    </button>
  );
}

interface ClusterItem {
  button: Button;
  label?: ReactNode;
}

/** ABXY と十字ボタンの、3×3 の 4 隅を空けた並び。 */
function Cluster({
  legend,
  buttons,
  bind,
  buttonClassName,
  className,
}: {
  legend: string;
  /** 上・左・右・下の順。 */
  buttons: readonly [ClusterItem, ClusterItem, ClusterItem, ClusterItem];
  bind: Bind;
  buttonClassName: string;
  /** コントローラーの中で並べる場所。 */
  className: string;
}) {
  const [top, left, right, bottom] = buttons;
  const cell = (item: ClusterItem) => (
    <PadButton bind={bind} className={buttonClassName} {...item} />
  );
  return (
    <fieldset className={`grid grid-cols-3 gap-[calc(var(--u)*0.06)] ${className}`}>
      <legend className="sr-only">{legend}</legend>
      <span />
      {cell(top)}
      <span />
      {cell(left)}
      <span />
      {cell(right)}
      <span />
      {cell(bottom)}
      <span />
    </fieldset>
  );
}

/**
 * Pro Controller を前から見た配置のボタンとスティック。ボタンもスティックも、押していた長さだけ入力する。
 *
 * 大きさは 1 つの単位 (--u、ABXY のボタン 1 つの直径) で決め、入る幅と画面の高さ (上のバーを除く) の両方に収まる
 * 値にする。幅が 36rem 以上あれば、Pro Controller と同じく左スティックと ABXY を上の外側に、十字ボタンと右スティックを
 * 下の内側にずらして左右に広げる。狭ければ、ずらさずに詰めて並べる。
 */
export function ControllerPanel({
  send,
  epoch,
  enabled,
}: {
  send: Send;
  /** 入力を捨てた回数。押し始めたときと離したときで違えば (止めた・接続が変わった)、離しても送らない。 */
  epoch: () => number;
  /** 入力を受け付けるか。受け付けない間は押し始めを受け付けず、押している途中の操作も忘れる。 */
  enabled: boolean;
}) {
  const chord = usePressChord(send, epoch, enabled);
  const { bind } = chord;
  const stickProps = { chord, enabled };
  return (
    <div className="@container">
      <div className="mx-auto flex w-fit touch-none select-none flex-col gap-[calc(var(--u)*0.3)] rounded-[calc(var(--u)*1.2)] bg-slate-200 p-[calc(var(--u)*0.4)] [--u:clamp(1.5rem,min(calc(100cqw/9.2),calc((100dvh_-_5rem)/9.8)),3rem)] [-webkit-touch-callout:none] @[36rem]:w-full @[36rem]:max-w-[calc(var(--u)*20)] @[36rem]:[--u:clamp(1.5rem,min(calc(100cqw/13.2),calc((100dvh_-_5rem)/9.8)),3rem)] dark:bg-slate-800">
        <div className="flex justify-between gap-2">
          <div className="flex flex-col items-start gap-[calc(var(--u)*0.08)]">
            <PadButton bind={bind} button="zl" className={SHOULDER_BACK} />
            <PadButton bind={bind} button="l" className={SHOULDER_FRONT} />
          </div>
          <div className="flex flex-col items-end gap-[calc(var(--u)*0.08)]">
            <PadButton bind={bind} button="zr" className={SHOULDER_BACK} />
            <PadButton bind={bind} button="r" className={SHOULDER_FRONT} />
          </div>
        </div>
        <div className="grid grid-cols-[repeat(3,auto)] items-center justify-items-center gap-x-[calc(var(--u)*0.15)] gap-y-[calc(var(--u)*0.3)] @[36rem]:grid-cols-[repeat(3,calc(var(--u)*1.6))_minmax(calc(var(--u)*1.7),1fr)_repeat(3,calc(var(--u)*1.6))]">
          <AnalogStick
            className="col-start-1 row-start-1 @[36rem]:col-span-2"
            stick="left"
            {...stickProps}
          />
          <div className={`col-start-2 row-start-1 ${CENTER}`}>
            <PadButton bind={bind} button="minus" className={SMALL} />
            <PadButton bind={bind} button="plus" className={SMALL} />
          </div>
          <Cluster
            bind={bind}
            buttonClassName={FACE}
            buttons={[{ button: "x" }, { button: "y" }, { button: "a" }, { button: "b" }]}
            className="col-start-3 row-start-1 @[36rem]:col-span-2 @[36rem]:col-start-6"
            legend="A B X Y ボタン"
          />
          <Cluster
            bind={bind}
            buttonClassName={`${FACE} rounded-[calc(var(--u)*0.2)]`}
            buttons={[
              { button: "up", label: "▲" },
              { button: "left", label: "◀" },
              { button: "right", label: "▶" },
              { button: "down", label: "▼" },
            ]}
            className="col-start-1 row-start-2 @[36rem]:col-span-2 @[36rem]:col-start-2"
            legend="十字ボタン"
          />
          <div className={`col-start-2 row-start-2 ${CENTER}`}>
            <PadButton
              bind={bind}
              button="capture"
              className={`${SMALL} rounded-[calc(var(--u)*0.2)]`}
              label={<CaptureIcon />}
            />
            <PadButton bind={bind} button="home" className={SMALL} label={<HomeIcon />} />
          </div>
          <AnalogStick
            className="col-start-3 row-start-2 @[36rem]:col-span-2 @[36rem]:col-start-5"
            stick="right"
            {...stickProps}
          />
        </div>
      </div>
    </div>
  );
}
