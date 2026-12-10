import { useEffect } from "react";

/**
 * Call `refresh` now and every `ms` after it answers, only while the tab is visible, and at once when
 * it's visible again: a hidden tab costs nothing, and coming back shows what's true now.
 */
export function usePollLoop(refresh: () => Promise<unknown>, ms: number) {
  useEffect(() => {
    let alive = true;
    let timer: ReturnType<typeof setTimeout>;
    const loop = async () => {
      if (document.visibilityState !== "hidden") await refresh();
      if (alive) timer = setTimeout(loop, ms);
    };
    void loop();
    const back = () => {
      if (document.visibilityState === "visible") void refresh();
    };
    document.addEventListener("visibilitychange", back);
    return () => {
      alive = false;
      clearTimeout(timer);
      document.removeEventListener("visibilitychange", back);
    };
  }, [refresh, ms]);
}
