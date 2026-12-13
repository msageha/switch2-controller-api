import { type ReactNode, useEffect, useId, useRef } from "react";

/** 画面の下から出るパネル (`<dialog>` の showModal)。外側を押すか Esc キーで閉じる。 */
export function Sheet({
  open,
  title,
  onClose,
  children,
}: {
  open: boolean;
  title: string;
  onClose: () => void;
  children: ReactNode;
}) {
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
    // biome-ignore lint/a11y/useKeyWithClickEvents: 外側 (backdrop) を押して閉じる操作。キーボードでは Esc で閉じる
    <dialog
      aria-labelledby={titleId}
      className="mx-auto mt-auto mb-0 max-h-[85dvh] w-full max-w-lg overflow-y-auto rounded-t-2xl bg-slate-50 px-4 pt-3 pb-[max(1rem,env(safe-area-inset-bottom))] text-slate-900 shadow-xl backdrop:bg-black/50 dark:bg-slate-900 dark:text-slate-100"
      // 開閉は open で決めるので、Esc キーでブラウザには閉じさせない。中の確認のダイアログの cancel も
      // React では伝わってくるので、このシート自身のときだけ閉じる
      onCancel={(event) => {
        if (event.target === event.currentTarget) {
          event.preventDefault();
          onClose();
        }
      }}
      // dialog 自身が target なのは、中身の外側 (backdrop) を押したとき
      onClick={(event) => {
        if (event.target === event.currentTarget) {
          onClose();
        }
      }}
      ref={dialog}
    >
      <div className="mb-3 flex items-center justify-between gap-3">
        <h2 className="font-bold text-lg" id={titleId}>
          {title}
        </h2>
        <button className="button" onClick={onClose} type="button">
          閉じる
        </button>
      </div>
      {children}
    </dialog>
  );
}
