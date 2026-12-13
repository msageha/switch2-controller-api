import {
  type KeyboardEvent,
  type MouseEvent,
  type PointerEvent,
  useCallback,
  useEffect,
  useRef,
  useState,
} from "react";

import { type Button, press, runMacro, tiltStick } from "@/api/client";
import { hapticTap, secondsBetween } from "@/components/gesture";
import { type Input, macroLines, type Press, segmentsOf } from "@/lib/pressTimeline";
import { BUTTON_NAMES } from "@/lib/terms";

type Send = (label: string, action: () => Promise<void>) => Promise<void>;

/** 押下と解放を伝えない起動 (支援技術の click) で押す秒数。押していた長さを測れないため。 */
const ACTIVATION_SECONDS = 0.1;

/** 押下と、送った結果の表示に使う名前。 */
interface NamedPress extends Press {
  name: string;
}

/** 押している指・キーがある間に押した押下の集まり。すべて離したときに、まとめて送る。 */
interface Session {
  presses: NamedPress[];
  /** 押し始めたときの、入力を捨てた回数。 */
  epoch: number;
  /** どれかが取り消された。いつ離すつもりだったか分からないので、この集まり全体を送らない。 */
  canceled: boolean;
}

/** 集まりを、入力の組が 1 つなら press・stick で、途中で変わったなら押した順と長さを macro の行で送る。 */
function requestFor(presses: readonly Press[]): (() => Promise<void>) | null {
  const segments = segmentsOf(presses);
  const [only] = segments;
  if (only === undefined) {
    return null;
  }
  if (segments.length === 1) {
    const seconds = secondsBetween(0, only.milliseconds);
    const buttons = only.inputs.flatMap((item) => (item.kind === "button" ? [item.button] : []));
    if (buttons.length === only.inputs.length) {
      return () => press(buttons, seconds);
    }
    const [input] = only.inputs;
    if (only.inputs.length === 1 && input?.kind === "stick") {
      return () => tiltStick(input.stick, { x: input.x, y: input.y, duration: seconds });
    }
  }
  const macro = segments.flatMap(macroLines).join("\n");
  return () => runMacro(macro);
}

/** Space・Enter で押す。キーボードでも、押していた長さを入力の秒数にする。 */
export const PRESS_KEYS: readonly string[] = [" ", "Enter"];

export interface PressBinding {
  onPointerDown: (event: PointerEvent<HTMLButtonElement>) => void;
  onPointerUp: (event: PointerEvent<HTMLButtonElement>) => void;
  onPointerCancel: (event: PointerEvent<HTMLButtonElement>) => void;
  onLostPointerCapture: (event: PointerEvent<HTMLButtonElement>) => void;
  onKeyDown: (event: KeyboardEvent<HTMLButtonElement>) => void;
  onKeyUp: (event: KeyboardEvent<HTMLButtonElement>) => void;
  onClick: (event: MouseEvent<HTMLButtonElement>) => void;
  onContextMenu: (event: MouseEvent<HTMLButtonElement>) => void;
  /** 押している間だけ付ける (押している見た目に使う)。 */
  "data-held": true | undefined;
}

export interface PressChord {
  /** ボタンの要素に付ける handler。 */
  bind: (button: Button) => PressBinding;
  /** 指 (key) で押し始めた。スティックのように離すまで入力が決まらなければ、input は null。 */
  down: (key: string, name: string, input: Input | null) => void;
  /**
   * key を離した。settle を渡すと入力をその値に決める (input が null なら、入力しなかったことにする)。
   * 押している指・キーが無くなれば、集まりを送る。
   */
  up: (key: string, settle?: { name: string; input: Input | null }) => void;
  /** key が取り消された (スクロールに奪われた等)。いつ離すつもりだったか分からないので、その集まり全体を送らない。 */
  cancel: (key: string) => void;
  /**
   * キー (id) で入力を押し始める。離したことはウィンドウの keyup で追う (フォーカスが別のボタンへ移っても押したままのため)。
   * キーの既定の動作 (click・スクロール) は止める。
   */
  keyDown: (id: string, event: KeyboardEvent, name: string, input: Input) => void;
  /** 押下と解放を伝えない起動 (支援技術の click、detail が 0) なら、button を短く押す。 */
  activate: (button: Button, event: MouseEvent) => void;
}

/**
 * ボタンとスティックを、押していた長さだけ入力する。時間の重なる押下 (マルチタッチ・複数のキー・スティックとボタン) は、
 * 入力の組と長さをそのまま送る。API は 1 回の入力として入力と秒数を受け取るので、押している指・キーが無くなったときに送る。
 * 押している間に入力を捨てた (止めた・接続が変わった) ときは、それまでに押したものは送らない。
 *
 * enabled が false の間は押し始めを受け付けず、押している途中のものも忘れる。無効にした fieldset の中のボタンにも、
 * ブラウザはポインターのイベントを届ける。
 */
export function usePressChord(send: Send, epoch: () => number, enabled: boolean): PressChord {
  const [held, setHeld] = useState<ReadonlySet<Button>>(new Set());
  // 押している指・キー (pointer:<id>・key:<対象>:<キー>) と、その押下
  const pressing = useRef(new Map<string, NamedPress>());
  const session = useRef<Session | null>(null);
  // キーで押したものの、離したことを追うウィンドウの listener の後片付け
  const keyTrackers = useRef(new Map<string, () => void>());
  const isEnabled = useRef(enabled);
  isEnabled.current = enabled;

  const showHeld = useCallback(() => {
    const buttons = new Set<Button>();
    for (const { input } of pressing.current.values()) {
      if (input?.kind === "button") {
        buttons.add(input.button);
      }
    }
    setHeld(buttons);
  }, []);

  const finish = useCallback(() => {
    const finished = session.current;
    session.current = null;
    if (finished === null || finished.canceled || finished.epoch !== epoch()) {
      return;
    }
    const request = requestFor(finished.presses);
    if (request === null) {
      return;
    }
    const names = [
      ...new Set(finished.presses.flatMap((item) => (item.input === null ? [] : [item.name]))),
    ];
    send(names.join(" + "), request);
  }, [send, epoch]);

  const forget = useCallback(() => {
    for (const untrack of keyTrackers.current.values()) {
      untrack();
    }
    keyTrackers.current.clear();
    pressing.current.clear();
    session.current = null;
  }, []);

  useEffect(() => {
    if (!enabled) {
      forget();
      showHeld();
    }
  }, [enabled, forget, showHeld]);

  // 画面を離れるときに、ウィンドウの listener を残さない
  useEffect(() => forget, [forget]);

  const down = useCallback(
    (key: string, name: string, input: Input | null) => {
      if (!isEnabled.current || pressing.current.has(key)) {
        return;
      }
      // 止めた・接続が変わった前に押し始めたものは送らないので忘れ、これから押すものを新しい集まりにする
      if (session.current !== null && session.current.epoch !== epoch()) {
        forget();
      }
      session.current ??= { presses: [], epoch: epoch(), canceled: false };
      const item: NamedPress = { name, input, startedAt: performance.now(), endedAt: null };
      session.current.presses.push(item);
      pressing.current.set(key, item);
      showHeld();
      hapticTap();
    },
    [epoch, forget, showHeld],
  );

  const up = useCallback(
    (key: string, settle?: { name: string; input: Input | null }) => {
      const item = pressing.current.get(key);
      if (item === undefined || session.current === null) {
        return;
      }
      pressing.current.delete(key);
      if (settle !== undefined) {
        item.name = settle.name;
        item.input = settle.input;
      }
      // 時計の精度が粗く押下と同じ時刻になっても、押した区間が残るよう、1 ms は押したことにする
      item.endedAt = Math.max(performance.now(), item.startedAt + 1);
      showHeld();
      if (pressing.current.size === 0) {
        finish();
      }
    },
    [finish, showHeld],
  );

  const cancel = useCallback(
    (key: string) => {
      if (!pressing.current.delete(key) || session.current === null) {
        return;
      }
      session.current.canceled = true;
      showHeld();
      if (pressing.current.size === 0) {
        finish();
      }
    },
    [finish, showHeld],
  );

  const keyDown = (id: string, event: KeyboardEvent, name: string, input: Input) => {
    event.preventDefault();
    const key = `key:${id}:${event.key}`;
    if (event.repeat) {
      return;
    }
    // 先に押し始めてから listener を置く (押し始めで古い集まりを忘れるときに、置いたばかりの listener まで外さないため)
    down(key, name, input);
    if (!pressing.current.has(key) || keyTrackers.current.has(key)) {
      return;
    }
    const untrack = () => {
      window.removeEventListener("keyup", onKeyUp);
      window.removeEventListener("blur", onWindowBlur);
      keyTrackers.current.delete(key);
    };
    const onKeyUp = (keyEvent: globalThis.KeyboardEvent) => {
      if (keyEvent.key === event.key) {
        untrack();
        up(key);
      }
    };
    // ウィンドウがフォーカスを失うと keyup は届かないので、取り消す
    const onWindowBlur = () => {
      untrack();
      cancel(key);
    };
    window.addEventListener("keyup", onKeyUp);
    window.addEventListener("blur", onWindowBlur);
    keyTrackers.current.set(key, untrack);
  };

  const activate = (button: Button, event: MouseEvent) => {
    if (event.detail === 0 && isEnabled.current && !held.has(button)) {
      send(BUTTON_NAMES[button], () => press([button], ACTIVATION_SECONDS));
    }
  };

  const bind = (button: Button): PressBinding => ({
    onPointerDown: (event) => {
      if (event.button !== 0 || !isEnabled.current) {
        return;
      }
      event.currentTarget.setPointerCapture(event.pointerId);
      down(`pointer:${event.pointerId}`, BUTTON_NAMES[button], { kind: "button", button });
    },
    onPointerUp: (event) => up(`pointer:${event.pointerId}`),
    onPointerCancel: (event) => cancel(`pointer:${event.pointerId}`),
    // 離した後にも起きる。そのときは押している指から消えているので、何もしない
    onLostPointerCapture: (event) => cancel(`pointer:${event.pointerId}`),
    onKeyDown: (event) => {
      if (PRESS_KEYS.includes(event.key)) {
        keyDown(button, event, BUTTON_NAMES[button], { kind: "button", button });
      }
    },
    // Space で click させない (押したことは keyDown と、ウィンドウの keyup で数える)
    onKeyUp: (event) => {
      if (PRESS_KEYS.includes(event.key)) {
        event.preventDefault();
      }
    },
    // 指・マウス・キーは押下と解放で送ったので、押下と解放を伝えない起動だけを送る
    onClick: (event) => activate(button, event),
    // 長押しで出るメニューを出さない
    onContextMenu: (event) => event.preventDefault(),
    "data-held": held.has(button) || undefined,
  });

  return { bind, down, up, cancel, keyDown, activate };
}
