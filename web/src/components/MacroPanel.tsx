import { useEffect, useId, useState } from "react";

import { runMacro } from "@/api/client";
import type { InputQueue } from "@/components/useInputQueue";

/** 書きかけの macro を、再読み込みしても残すための localStorage のキー。 */
const DRAFT_KEY = "switch2-controller:macro-draft";

const EXAMPLE = `# 例: A を 3 回押す
LOOP 3
  A 0.1s
  0.2s
# 左スティックを上に倒しながら B を押す
L_STICK@+000+100 B 0.5s`;

/** 書き方の要点。全体は API の文書 (/docs の MacroRequest) にある。 */
const SYNTAX: readonly { code: string; meaning: string }[] = [
  { code: "A B 0.1s", meaning: "A と B を同時に 0.1 秒押す" },
  { code: "0.5s", meaning: "何も押さずに 0.5 秒待つ" },
  { code: "L_STICK@+100-050 0.3s", meaning: "左スティックを右へ 100・下へ 50 倒す" },
  { code: "LOOP 3", meaning: "字下げした続く行を 3 回繰り返す" },
  { code: "HOLD ZL", meaning: "字下げした続く行の間 ZL を押し続ける" },
  { code: "# メモ", meaning: "コメント" },
];

/**
 * 書きかけを残す localStorage で operation を行う。サイトのデータの保存を止めたブラウザでは、localStorage を読む・
 * 書くと SecurityError (容量を超えると QuotaExceededError) になるので、そのときは undefined を返す。
 */
function withDraftStorage<T>(operation: (storage: Storage) => T): T | undefined {
  try {
    return operation(localStorage);
  } catch (cause) {
    if (cause instanceof DOMException) {
      return undefined;
    }
    throw cause;
  }
}

/** 複数の入力を、間の秒数ごと 1 回で送る macro。書式の誤りは API が行番号付きで返し、入力の結果に出る。 */
export function MacroPanel({ queue }: { queue: InputQueue }) {
  const [macro, setMacro] = useState("");
  // 送り終えるまで次を受け付けない。続けて押すと同じ macro が 2 回積まれ、Switch で 2 回実行される
  const [sending, setSending] = useState(false);
  // サイトのデータの保存を止めたブラウザでは、書きかけを残せない
  const [draftSaved, setDraftSaved] = useState(true);
  const id = useId();

  // 静的な HTML には書きかけを入れず、ブラウザで読み込んだ後に戻す
  useEffect(() => {
    const draft = withDraftStorage((storage) => storage.getItem(DRAFT_KEY));
    if (draft === undefined) {
      setDraftSaved(false);
    } else {
      setMacro(draft ?? "");
    }
  }, []);

  const edit = (value: string) => {
    setMacro(value);
    const saved = withDraftStorage((storage) => {
      storage.setItem(DRAFT_KEY, value);
      return true;
    });
    setDraftSaved(saved === true);
  };

  return (
    <form
      className="flex flex-col gap-3"
      onSubmit={(event) => {
        event.preventDefault();
        if (sending) {
          return;
        }
        setSending(true);
        queue
          .send("マクロ", queue.stamp(), (epoch) => runMacro(macro, epoch))
          .finally(() => setSending(false));
      }}
    >
      <div className="flex items-start justify-between gap-3">
        <div className="flex flex-col gap-0.5">
          <label className="font-bold text-lg" htmlFor={id}>
            マクロ
          </label>
          <p className="muted">ボタンを押す順番と長さを書いて、まとめて送ります。</p>
        </div>
        <button
          className="button"
          disabled={macro !== ""}
          onClick={() => edit(EXAMPLE)}
          title="空のときに、例を書き入れます"
          type="button"
        >
          例を入れる
        </button>
      </div>
      <textarea
        autoCapitalize="characters"
        autoComplete="off"
        className="field min-h-48 py-2 font-mono"
        id={id}
        onChange={(event) => edit(event.target.value)}
        placeholder={EXAMPLE}
        required={true}
        spellCheck={false}
        value={macro}
      />
      {!draftSaved && (
        <p className="muted">
          このブラウザはサイトのデータを保存しないので、書きかけは再読み込みで消えます。
        </p>
      )}
      <details className="text-sm">
        <summary className="cursor-pointer font-semibold">書き方</summary>
        <p className="muted mt-2">
          1 行に、同時に押すボタンと、押し続ける秒数を書きます。上の行から順に送ります。
        </p>
        <dl className="mt-2 grid grid-cols-[auto_1fr] gap-x-4 gap-y-1">
          {SYNTAX.map(({ code, meaning }) => (
            <div className="contents" key={code}>
              <dt>
                <code className="font-mono">{code}</code>
              </dt>
              <dd className="muted">{meaning}</dd>
            </div>
          ))}
        </dl>
        <p className="muted mt-2">
          使えるボタンの名前: A B X Y L R ZL ZR PLUS (+) MINUS (−) HOME CAPTURE (キャプチャー)
          L_STICK_PRESS R_STICK_PRESS (スティックの押し込み) DPAD_UP DPAD_DOWN DPAD_LEFT DPAD_RIGHT
          (十字ボタン)。くわしい書き方は API の説明 (/docs の MacroRequest) にあります。
        </p>
      </details>
      <div>
        <button className="button button-primary" disabled={sending} type="submit">
          マクロを送る
        </button>
      </div>
    </form>
  );
}
