import { type KeyboardEvent, type PointerEvent, useEffect, useRef, useState } from "react";

import type { Stick } from "@/api/client";
import { PRESS_KEYS, type PressChord } from "@/components/usePressChord";
import type { Input } from "@/lib/pressTimeline";
import { BUTTON_NAMES } from "@/lib/terms";

/** API が受け付けるスティックの値の上限 (-100〜100)。 */
const FULL_TILT = 100;
/** 倒した量がこれより小さければ、倒さずに押し込んだものとする。指を置いたときのぶれを倒した入力にしない。 */
const DEAD_ZONE = 20;
/** いっぱいに倒すのに要る指の移動量と、そのときにノブを動かす距離の、土台の直径に対する割合。 */
const TRAVEL_RATIO = 0.3;
/** ノブの直径の、土台の直径に対する割合 (クラスの inset-[22%])。 */
const KNOB_RATIO = 0.56;
const PERCENT = 100;
/** いっぱいに倒したときにノブを動かす距離の、ノブの直径に対する割合 (%)。transform の % はノブ自身の大きさを基準にする。 */
const KNOB_SHIFT_PERCENT = (TRAVEL_RATIO / KNOB_RATIO) * PERCENT;
/** 倒した量 1 あたりの、ノブの傾き (度)。いっぱいに倒すと 25 度傾けて、立体の向きで倒した方向を見せる。 */
const DEGREES_PER_TILT = 0.25;
/** 右から反時計回りの 8 方向の名前 (送った結果の表示に使う)。 */
const DIRECTION_NAMES = ["右", "右上", "上", "左上", "左", "左下", "下", "右下"] as const;

/** 倒している向きと量。x・y は右・上が正。 */
interface Tilt {
  x: number;
  y: number;
}

const ARROW_KEYS: Readonly<Record<string, Tilt>> = {
  ArrowUp: { x: 0, y: FULL_TILT },
  ArrowDown: { x: 0, y: -FULL_TILT },
  ArrowLeft: { x: -FULL_TILT, y: 0 },
  ArrowRight: { x: FULL_TILT, y: 0 },
};

/** 指の操作。倒した量は、指を置いた位置からの移動を、ノブを動かせる距離 (travel、px) に対する割合で測る。 */
interface PointerGesture {
  pointerId: number;
  startX: number;
  startY: number;
  travel: number;
  /** デッドゾーンを越えたか。一度越えたら、中央へ戻しても押し込みにしない。 */
  tilting: boolean;
}

/** 指の移動 (px) を倒す量にする。円の外は、同じ向きの円の縁にそろえる。 */
function tiltOf(dx: number, dy: number, travel: number): Tilt {
  const x = (dx / travel) * FULL_TILT;
  const y = (-dy / travel) * FULL_TILT;
  const scale = Math.min(1, FULL_TILT / Math.max(Math.hypot(x, y), 1));
  return { x: Math.round(x * scale), y: Math.round(y * scale) };
}

function signed(value: number): string {
  return value > 0 ? `+${value}` : String(value);
}

/** 倒した向きを、8 方向の名前で表す。 */
function directionName({ x, y }: Tilt): string {
  const step = (2 * Math.PI) / DIRECTION_NAMES.length;
  const index = Math.round(Math.atan2(y, x) / step);
  return DIRECTION_NAMES[(index + DIRECTION_NAMES.length) % DIRECTION_NAMES.length] ?? "";
}

/**
 * ドラッグして倒すアナログスティック。ドラッグした向きと距離に、離すまでの時間だけ倒す。動かさずに押すと、
 * 押していた時間だけ押し込む (L3・R3)。倒す操作も押し込みも、ボタンと同じ集まり (chord) に入れるので、
 * ボタンや反対のスティックと重ねた操作は、重なったとおりに送られる。
 *
 * API は、決めた値と秒数の入力を 1 回ずつ受け付けるので、倒している間に送り続けるのではなく、離したときに送る。
 */
export function AnalogStick({
  stick,
  chord,
  enabled,
  className,
}: {
  stick: Stick;
  /** 押下を集めて送る。 */
  chord: PressChord;
  /** 入力を受け付けるか。受け付けなくなったら、操作の途中でも忘れる。 */
  enabled: boolean;
  /** コントローラーの中で並べる場所。 */
  className: string;
}) {
  // 指で倒している量。キーで倒している量は chord が持つ
  const [dragTilt, setDragTilt] = useState<Tilt | null>(null);
  const gesture = useRef<PointerGesture | null>(null);
  const keyTilt = chord.heldTilts.get(stick);
  const tilt = dragTilt ?? keyTilt ?? null;
  const stickName = stick === "left" ? "左スティック" : "右スティック";
  const pressButton = stick === "left" ? "l3" : "r3";
  const knobLabel = stick === "left" ? "L" : "R";

  useEffect(() => {
    if (!enabled) {
      gesture.current = null;
      setDragTilt(null);
    }
  }, [enabled]);

  const settleOf = (
    final: Tilt,
    current: PointerGesture,
  ): { name: string; input: Input | null } => {
    const tilted = Math.hypot(final.x, final.y) >= DEAD_ZONE;
    if (tilted) {
      return {
        name: `${stickName} (${directionName(final)})`,
        input: { kind: "stick", stick, ...final },
      };
    }
    // 倒した後に中央へ戻して離したときは、何も入力しなかったことにする
    if (current.tilting) {
      return { name: stickName, input: null };
    }
    return { name: BUTTON_NAMES[pressButton], input: { kind: "button", button: pressButton } };
  };

  const pointerTilt = (event: PointerEvent, current: PointerGesture) =>
    tiltOf(event.clientX - current.startX, event.clientY - current.startY, current.travel);

  const onPointerDown = (event: PointerEvent<HTMLButtonElement>) => {
    // 無効にした fieldset の中でも、ブラウザはポインターのイベントを届ける
    if (event.button !== 0 || gesture.current !== null || keyTilt !== undefined || !enabled) {
      return;
    }
    event.currentTarget.setPointerCapture(event.pointerId);
    gesture.current = {
      pointerId: event.pointerId,
      startX: event.clientX,
      startY: event.clientY,
      travel: event.currentTarget.getBoundingClientRect().width * TRAVEL_RATIO,
      tilting: false,
    };
    setDragTilt({ x: 0, y: 0 });
    // 倒すか押し込むかは離すまで決まらない
    chord.down(`pointer:${event.pointerId}`, stickName, null);
  };

  const onPointerMove = (event: PointerEvent<HTMLButtonElement>) => {
    const { current } = gesture;
    if (current === null || current.pointerId !== event.pointerId) {
      return;
    }
    const next = pointerTilt(event, current);
    setDragTilt(next);
    if (Math.hypot(next.x, next.y) >= DEAD_ZONE) {
      current.tilting = true;
    }
  };

  const onPointerUp = (event: PointerEvent<HTMLButtonElement>) => {
    const { current } = gesture;
    if (current === null || current.pointerId !== event.pointerId) {
      return;
    }
    gesture.current = null;
    setDragTilt(null);
    chord.up(`pointer:${event.pointerId}`, settleOf(pointerTilt(event, current), current));
  };

  // スクロールや別の操作に奪われたときは、どこまで倒すつもりだったか分からないので送らない
  const onPointerLost = (event: PointerEvent<HTMLButtonElement>) => {
    if (gesture.current?.pointerId === event.pointerId) {
      gesture.current = null;
      setDragTilt(null);
      chord.cancel(`pointer:${event.pointerId}`);
    }
  };

  // Space・Enter は押し込み、矢印キーはその向きにいっぱいに倒す。離したことは chord がウィンドウの keyup で追う
  const onKeyDown = (event: KeyboardEvent<HTMLButtonElement>) => {
    if (PRESS_KEYS.includes(event.key)) {
      chord.keyDown(stick, event, BUTTON_NAMES[pressButton], {
        kind: "button",
        button: pressButton,
      });
      return;
    }
    const direction = ARROW_KEYS[event.key];
    if (direction === undefined) {
      return;
    }
    // 倒している間は別の向きを受け付けない。重ねると、送る値 (API は後に押した向きを使う) と、先に離したときの
    // ノブの見た目が食い違う
    if ((gesture.current !== null || keyTilt !== undefined) && !event.repeat) {
      event.preventDefault();
      return;
    }
    chord.keyDown(stick, event, `${stickName} (${directionName(direction)})`, {
      kind: "stick",
      stick,
      ...direction,
    });
  };

  // Space で click させない
  const onKeyUp = (event: KeyboardEvent<HTMLButtonElement>) => {
    if (PRESS_KEYS.includes(event.key)) {
      event.preventDefault();
    }
  };

  return (
    <button
      aria-label={`${stickName}。指でずらした向きに、離すまで倒します。動かさずに押すと押し込みます。矢印キーでも倒せます`}
      className={`relative size-[calc(var(--u)*3)] touch-none select-none rounded-full bg-[radial-gradient(circle_at_50%_40%,#cbd5e1,#94a3b8_70%,#64748b)] shadow-[inset_0_4px_10px_rgb(0_0_0/0.35)] [perspective:20rem] disabled:cursor-not-allowed disabled:opacity-40 dark:bg-[radial-gradient(circle_at_50%_40%,#64748b,#334155_70%,#1e293b)] ${className}`}
      // 押下と解放を伝えない起動 (支援技術の click) は、押し込みを押していなければ短く押す
      onClick={(event) => chord.activate(pressButton, event)}
      // 長押しで出るメニューを出さない
      onContextMenu={(event) => event.preventDefault()}
      onKeyDown={onKeyDown}
      onKeyUp={onKeyUp}
      onLostPointerCapture={onPointerLost}
      onPointerCancel={onPointerLost}
      onPointerDown={onPointerDown}
      onPointerMove={onPointerMove}
      onPointerUp={onPointerUp}
      type="button"
    >
      <span
        aria-hidden="true"
        className={`absolute inset-[22%] flex items-center justify-center rounded-full bg-[radial-gradient(circle_at_35%_30%,#94a3b8,#334155_55%,#0f172a)] font-bold text-[calc(var(--u)*0.4)] text-slate-200 tabular-nums shadow-[0_6px_10px_rgb(0_0_0/0.4),inset_0_-3px_6px_rgb(0_0_0/0.5)] ${tilt === null ? "transition-transform duration-150 ease-out" : ""}`}
        // 倒している間だけ動かす。静的な HTML には style を出さない (CSP がインラインの style 属性を許さない)。
        // biome-ignore lint/style/noInlineStyles: 指の位置で連続して変わる値は、クラスでは表せない
        style={
          tilt === null
            ? undefined
            : {
                transform: `translate(${(tilt.x / FULL_TILT) * KNOB_SHIFT_PERCENT}%, ${(-tilt.y / FULL_TILT) * KNOB_SHIFT_PERCENT}%) rotateX(${tilt.y * DEGREES_PER_TILT}deg) rotateY(${tilt.x * DEGREES_PER_TILT}deg)`,
              }
        }
      >
        {/* 指をかける縁の溝 */}
        <span className="absolute inset-[12%] rounded-full border border-slate-500/60" />
        {/* 倒している間は、倒している値を出す (マウスでは見える。指では隠れるが、場所を取らない) */}
        {tilt === null || (tilt.x === 0 && tilt.y === 0) ? (
          knobLabel
        ) : (
          <span className="flex flex-col items-center leading-tight">
            <span>{signed(tilt.x)}</span>
            <span>{signed(tilt.y)}</span>
          </span>
        )}
      </span>
    </button>
  );
}
