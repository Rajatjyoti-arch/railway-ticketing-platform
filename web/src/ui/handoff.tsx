import { useEffect, useState, type ReactNode } from "react";
import { Bones } from "../pages";
import { still } from "./motion";

/** The outline dissolves row by row over the real content, instead of being swapped for it. */
export function Handoff({ kind, ready, children }: { kind: Parameters<typeof Bones>[0]["kind"]; ready: boolean; children: ReactNode }) {
  const [was, setWas] = useState(ready);
  const [leaving, setLeaving] = useState(false);
  if (ready !== was) { setWas(ready); setLeaving(ready && !still()); }
  useEffect(() => {
    if (!leaving) return;
    const timer = setTimeout(() => setLeaving(false), 800);
    return () => clearTimeout(timer);
  }, [leaving]);
  return <div className="handoff" data-leaving={leaving || undefined}>
    {ready ? leaving && <div className="handed" aria-hidden="true"><Bones kind={kind} /></div> : <Bones kind={kind} />}
    {ready && children}
  </div>;
}
