/** 押していた長さを入力の秒数にする操作 (ボタンとスティック) で共有する決まり。 */

/** 入力の秒数の範囲。API は 0 より大きく 60 秒以下を受け付け、nuxbt が入力を進める周期より短い値は効かない。 */
const MIN_SECONDS = 0.05;
const MAX_SECONDS = 60;
const MILLISECONDS_PER_SECOND = 1000;
/** 押し始めたときの振動の長さ (ms)。指に押したことを伝えるだけの、気づく最小限の長さにする。 */
const HAPTIC_MILLISECONDS = 8;

/** 押し始めた時刻から離した時刻 (どちらも performance.now()) までを、API が受け付ける範囲の秒数 (小数 3 桁) にする。 */
export function secondsBetween(startedAt: number, endedAt: number): number {
  const seconds = Math.round(endedAt - startedAt) / MILLISECONDS_PER_SECOND;
  return Math.min(MAX_SECONDS, Math.max(MIN_SECONDS, seconds));
}

/** 押し始めた時刻 (performance.now()) から今までを、API が受け付ける範囲の秒数にする。 */
export function secondsSince(startedAt: number): number {
  return secondsBetween(startedAt, performance.now());
}

/** 押し始めたことを振動で伝える。振動できない端末 (iOS の Safari 等) では何もしない。 */
export function hapticTap(): void {
  if ("vibrate" in navigator) {
    navigator.vibrate(HAPTIC_MILLISECONDS);
  }
}
