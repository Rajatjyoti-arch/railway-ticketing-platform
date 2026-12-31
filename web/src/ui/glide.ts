import { useLayoutEffect, useRef } from "react";
import { still } from "./motion";

/** Measures the current item, so one marker can glide between items instead of blinking. The look is in ui.css. */
export function useGlide<T extends HTMLElement>(current: string, squash = false) {
  const box = useRef<T>(null);
  const place = useRef(() => {}), at = useRef<number>(undefined);
  place.current = () => {
    const group = box.current, item = group?.querySelector<HTMLElement>(current);
    if (!group) return;
    group.toggleAttribute("data-glide", !!item);
    if (!item) { group.removeAttribute("data-moves"); return; }
    for (const [name, size] of [["x", item.offsetLeft], ["y", item.offsetTop], ["w", item.offsetWidth], ["h", item.offsetHeight]] as const)
      group.style.setProperty(`--glide-${name}`, `${size}px`);
    // It stretches as it leaves, flattens against the far side, then settles.
    if (squash && at.current !== undefined && at.current !== item.offsetLeft && !still()) {
      const side = item.offsetLeft > at.current ? "100% 50%" : "0% 50%";
      group.animate({ scale: ["1 1", "1.16 .84", ".82 1.08", "1.05 .97", "1 1"], transformOrigin: Array(5).fill(side) },
        { duration: 520, easing: "ease-out", pseudoElement: "::before" });
    }
    at.current = item.offsetLeft;
    // The first position is where it starts, not somewhere it travels to.
    if (!group.hasAttribute("data-moves")) requestAnimationFrame(() => group.setAttribute("data-moves", ""));
  };
  useLayoutEffect(() => place.current());
  useLayoutEffect(() => {
    const watch = new ResizeObserver(() => place.current());
    if (box.current) { watch.observe(box.current); for (const item of box.current.children) watch.observe(item); }
    return () => watch.disconnect();
  }, []);
  return box;
}
