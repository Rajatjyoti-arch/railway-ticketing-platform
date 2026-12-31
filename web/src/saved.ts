import { useCallback, useEffect, useState } from "react";

/** From and to codes. Each account on this device has its own list, so a shared computer does not mix them. */
export type Route = [from: string, to: string];
const most = 12;
/** Private windows can refuse storage. The list then lasts as long as the page. */
const unstored = new Map<string, Route[]>();
const read = (key: string): Route[] => {
  const held = unstored.get(key);
  if (held) return held;
  try {
    const kept: unknown = JSON.parse(localStorage.getItem(key) ?? "[]");
    return Array.isArray(kept) ? kept.filter((r): r is Route => Array.isArray(r) && r.length === 2 && r.every(code => typeof code === "string")).slice(0, most) : [];
  } catch { return []; }
};
export function useSaved(owner: string | undefined) {
  const key = `saved-routes:${owner ?? "guest"}`;
  const [shown, setShown] = useState(key), [routes, setRoutes] = useState(() => read(key));
  // Change lists while drawing. An effect would first show the other account's hearts for a moment.
  if (shown !== key) { setShown(key); setRoutes(read(key)); }
  useEffect(() => {
    // Another tab may change the list too.
    const update = (event: StorageEvent) => { if (event.key === key) setRoutes(read(key)); };
    addEventListener("storage", update);
    return () => removeEventListener("storage", update);
  }, [key]);
  const save = useCallback((route: Route, on: boolean) => {
    const rest = read(key).filter(([from, to]) => from !== route[0] || to !== route[1]);
    const next = on ? [route, ...rest].slice(0, most) : rest;
    try { localStorage.setItem(key, JSON.stringify(next)); unstored.delete(key); } catch { unstored.set(key, next); }
    setRoutes(next);
  }, [key]);
  return { routes, save };
}
