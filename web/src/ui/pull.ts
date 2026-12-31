import { useCallback, useEffect, useRef } from "react";
import { still } from "./motion";

const FAR = 76;

/** Pull the page down from the top to refresh. The further it goes, the harder it pulls back, and it springs home on release. */
export function usePull<T extends HTMLElement>(refresh: () => Promise<unknown>) {
  const work = useRef(refresh);
  useEffect(() => { work.current = refresh; }, [refresh]);
  return useCallback((page: T) => {
    let start: [number, number] | null = null, pulled = 0, pulling = false, busy = false;
    const show = (distance: number) => { page.style.setProperty("--pull", `${still() ? 0 : distance}px`); page.style.setProperty("--pulled", String(Math.min(1, distance / FAR))); };
    const down = (event: TouchEvent) => { start = scrollY <= 0 && !busy && event.touches.length === 1 ? [event.touches[0]!.clientX, event.touches[0]!.clientY] : null; };
    const move = (event: TouchEvent) => {
      if (!start) return;
      const x = event.touches[0]!.clientX - start[0], y = event.touches[0]!.clientY - start[1];
      // A sideways or upward finger is doing something else.
      if (!pulling && (y < 6 || Math.abs(x) > y)) { if (y < -2 || Math.abs(x) > 10) start = null; return; }
      pulling = true;
      if (event.cancelable) event.preventDefault();
      pulled = 150 * (1 - Math.exp(-Math.max(0, y) / 190));
      page.dataset.pull = pulled >= FAR ? "ready" : "more";
      show(pulled);
    };
    const up = () => {
      if (!pulling) { start = null; return; }
      const go = pulled >= FAR;
      start = null; pulling = false; pulled = 0;
      if (!go) { page.dataset.pull = "home"; show(0); return; }
      busy = true;
      page.dataset.pull = "busy";
      show(56);
      // Long enough to be seen, even when the answer is instant.
      void Promise.all([work.current(), new Promise(done => setTimeout(done, 450))]).finally(() => { busy = false; page.dataset.pull = "home"; show(0); });
    };
    page.addEventListener("touchstart", down, { passive: true });
    page.addEventListener("touchmove", move, { passive: false });
    page.addEventListener("touchend", up);
    page.addEventListener("touchcancel", up);
    // The browser's own pull would reload the whole site.
    document.documentElement.style.overscrollBehaviorY = "contain";
    return () => {
      page.removeEventListener("touchstart", down); page.removeEventListener("touchmove", move);
      page.removeEventListener("touchend", up); page.removeEventListener("touchcancel", up);
      document.documentElement.style.overscrollBehaviorY = "";
    };
  }, []);
}
