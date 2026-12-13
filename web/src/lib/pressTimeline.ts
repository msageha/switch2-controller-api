import type { Button, Stick } from "@/api/client";

/** macro の 1 行の秒数の上限 (API の MAX_STEP_SECONDS)。 */
const MAX_LINE_SECONDS = 60;
const MILLISECONDS_PER_SECOND = 1000;
/**
 * 入力の組が 1 つだけの押下 (1 回叩いた等) を押したままにする最短の長さ。ゲームは入力をフレーム (60 fps で約 17 ms)
 * ごとに読むので、それより短く叩くと届かないことがある。
 */
const MIN_SINGLE_MILLISECONDS = 50;
/** macro のスティックの値の桁数 (符号を除く)。 */
const STICK_DIGITS = 3;

/** macro で使うボタンの名前。 */
const BUTTON_TOKENS: Record<Button, string> = {
  a: "A",
  b: "B",
  x: "X",
  y: "Y",
  l: "L",
  r: "R",
  zl: "ZL",
  zr: "ZR",
  plus: "PLUS",
  minus: "MINUS",
  home: "HOME",
  capture: "CAPTURE",
  l3: "L_STICK_PRESS",
  r3: "R_STICK_PRESS",
  up: "DPAD_UP",
  down: "DPAD_DOWN",
  left: "DPAD_LEFT",
  right: "DPAD_RIGHT",
};

const STICK_TOKENS: Record<Stick, string> = { left: "L_STICK", right: "R_STICK" };

/** 区間の入力を並べる順。並び順だけが違う組を、同じ組として比べるため。 */
const TOKEN_ORDER = [...Object.values(BUTTON_TOKENS), ...Object.values(STICK_TOKENS)];

function signed(value: number): string {
  return `${value < 0 ? "-" : "+"}${String(Math.abs(value)).padStart(STICK_DIGITS, "0")}`;
}

/** macro の 1 つの入力の書き方 (例: `A`、`L_STICK@+100-050`)。 */
function tokenOf(input: Input): string {
  if (input.kind === "button") {
    return BUTTON_TOKENS[input.button];
  }
  return `${STICK_TOKENS[input.stick]}@${signed(input.x)}${signed(input.y)}`;
}

function orderOf(input: Input): number {
  return TOKEN_ORDER.indexOf(
    input.kind === "button" ? BUTTON_TOKENS[input.button] : STICK_TOKENS[input.stick],
  );
}

/** 入力が変わらない区間。inputs が空なら、何も入力していない区間。 */
interface Segment {
  inputs: Input[];
  milliseconds: number;
}

/**
 * 押下の時刻から、入力の組が変わるごとの区間を、押した順に組む。入力の無い押下 (倒した後に中央へ戻して取り消した
 * スティック) が間をつないだ区間は、何も入力しない区間になる。
 */
function segmentsOf(presses: readonly Press[]): Segment[] {
  const finished = presses.filter(
    (item): item is Press & { input: Input; endedAt: number } =>
      item.input !== null && item.endedAt !== null,
  );
  const points = [...new Set(finished.flatMap((item) => [item.startedAt, item.endedAt]))].sort(
    (left, right) => left - right,
  );
  const segments: Segment[] = [];
  for (const [index, from] of points.slice(0, -1).entries()) {
    const to = points[index + 1] ?? from;
    // 同じボタンを 2 本の指で押した重なりも、1 つの入力として前後の区間とつなげる
    const byToken = new Map(
      finished
        .filter((item) => item.startedAt <= from && item.endedAt >= to)
        .map((item) => [tokenOf(item.input), item.input]),
    );
    const inputs = [...byToken.values()].sort((left, right) => orderOf(left) - orderOf(right));
    const last = segments.at(-1);
    if (last !== undefined && last.inputs.map(tokenOf).join() === inputs.map(tokenOf).join()) {
      last.milliseconds += to - from;
    } else {
      segments.push({ inputs, milliseconds: to - from });
    }
  }
  return segments;
}

/**
 * 区間を macro の行 (同時に入れる入力と秒数) にする。秒数は小数 3 桁で、1 行 60 秒までなので、長い区間は同じ入力の行に
 * 分ける (切り詰めると、後の入力の時刻がずれる)。
 */
function macroLines({ inputs, milliseconds }: Segment): string[] {
  const tokens = inputs.map(tokenOf);
  const lines: string[] = [];
  let rest = Math.round(milliseconds);
  while (rest > 0) {
    const chunk = Math.min(rest, MAX_LINE_SECONDS * MILLISECONDS_PER_SECOND);
    lines.push([...tokens, `${chunk / MILLISECONDS_PER_SECOND}s`].join(" "));
    rest -= chunk;
  }
  return lines;
}

/** 1 つの入力。ボタンを押すか、スティックを x・y (右・上が正、-100〜100) に倒す。 */
export type Input =
  | { kind: "button"; button: Button }
  | { kind: "stick"; stick: Stick; x: number; y: number };

/**
 * 1 回の押下 (ボタン・スティック)。押した時刻と、離した時刻 (押している間は null)。
 * スティックは離すまで倒した値が決まらないので、input も離すまで null。
 */
export interface Press {
  input: Input | null;
  startedAt: number;
  endedAt: number | null;
}

/** 押下を、押した順と長さのとおりに入力する macro にする。入力が無ければ null。 */
export function macroOf(presses: readonly Press[]): string | null {
  const segments = segmentsOf(presses);
  const [only] = segments;
  if (only === undefined) {
    return null;
  }
  if (segments.length === 1) {
    only.milliseconds = Math.max(only.milliseconds, MIN_SINGLE_MILLISECONDS);
  }
  return segments.flatMap(macroLines).join("\n");
}
