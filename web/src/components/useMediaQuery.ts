import { useCallback, useSyncExternalStore } from "react";

/**
 * media query に合うか。静的な HTML を作るときは合わないものとし、ブラウザで読み込んだ後に合わせる。
 */
export function useMediaQuery(query: string): boolean {
  const subscribe = useCallback(
    (onChange: () => void) => {
      const list = window.matchMedia(query);
      list.addEventListener("change", onChange);
      return () => list.removeEventListener("change", onChange);
    },
    [query],
  );
  return useSyncExternalStore(
    subscribe,
    () => window.matchMedia(query).matches,
    () => false,
  );
}
