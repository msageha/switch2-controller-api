import type { ErrorDescription } from "@/lib/terms";

/** 失敗の説明。次に何をすればよいかを先に、サーバーが返した理由 (英語のことがある) を小さく後に出す。 */
export function ErrorText({ error, prefix }: { error: ErrorDescription; prefix?: string }) {
  return (
    <span className="flex flex-col gap-1">
      <span>
        {prefix}
        {error.message}
      </span>
      {error.detail !== null && error.detail !== "" && (
        <span className="whitespace-pre-line text-xs opacity-80">詳細: {error.detail}</span>
      )}
    </span>
  );
}
