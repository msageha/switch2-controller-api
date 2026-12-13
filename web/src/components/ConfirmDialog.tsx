import { type ReactNode, useEffect, useId, useRef } from "react";

interface ConfirmDialogProps {
  open: boolean;
  title: string;
  confirmLabel: string;
  onConfirm: () => void;
  onCancel: () => void;
  children: ReactNode;
}

/** Switch との接続を切る操作の前に、何が変わるかを示して確かめる。 */
export function ConfirmDialog({
  open,
  title,
  confirmLabel,
  onConfirm,
  onCancel,
  children,
}: ConfirmDialogProps) {
  const dialog = useRef<HTMLDialogElement>(null);
  const titleId = useId();

  useEffect(() => {
    if (open) {
      dialog.current?.showModal();
    } else {
      dialog.current?.close();
    }
  }, [open]);

  return (
    <dialog
      aria-labelledby={titleId}
      className="m-auto w-[calc(100%-2rem)] max-w-lg rounded-2xl bg-white p-5 text-slate-900 shadow-xl backdrop:bg-black/50 sm:p-6 dark:bg-slate-900 dark:text-slate-100"
      // Esc キーで閉じる操作。開閉は open で決めるので、ブラウザには閉じさせない。
      onCancel={(event) => {
        event.preventDefault();
        onCancel();
      }}
      ref={dialog}
    >
      <h2 className="mb-3 font-semibold text-lg" id={titleId}>
        {title}
      </h2>
      <div className="mb-6 flex flex-col gap-2 text-sm">{children}</div>
      <div className="flex flex-col-reverse gap-2 sm:flex-row sm:justify-end">
        <button className="button" onClick={onCancel} type="button">
          キャンセル
        </button>
        <button className="button button-danger" onClick={onConfirm} type="button">
          {confirmLabel}
        </button>
      </div>
    </dialog>
  );
}
