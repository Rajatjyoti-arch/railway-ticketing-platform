import { useLayoutEffect, useRef } from "react";

/** Measures the current item, so one marker can glide between items instead of blinking. The look is in ui.css. */
export function useGlide<T extends HTMLElement>(current: string) {
  const box = useRef<T>(null);
  const place = useRef(() => {});
  place.current = () => {
    const group = box.current, item = group?.querySelector<HTMLElement>(current);
    if (!group) return;
    group.toggleAttribute("data-glide", !!item);
    if (!item) { group.removeAttribute("data-moves"); return; }
    for (const [name, size] of [["x", item.offsetLeft], ["y", item.offsetTop], ["w", item.offsetWidth], ["h", item.offsetHeight]] as const)
      group.style.setProperty(`--glide-${name}`, `${size}px`);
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
