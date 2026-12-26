import { useEffect, useState } from "react";

/** Copies, then draws a tick in place of its icon to say so. */
export function Copy({ text, name }: { text: string; name: string }) {
  const [state, setState] = useState<"idle" | "done" | "failed">("idle");
  useEffect(() => {
    if (state === "idle") return;
    const timer = setTimeout(() => setState("idle"), 2200);
    return () => clearTimeout(timer);
  }, [state]);
  return <><button type="button" className="copy no-print" aria-label={name} data-state={state}
    onClick={() => { navigator.clipboard?.writeText(text).then(() => setState("done"), () => setState("failed")) ?? setState("failed"); }}>
    <svg viewBox="0 0 24 24" aria-hidden="true"><path className="sheets" d="M9 9h10.5v10.5H9zM15 9V4.5H4.5V15H9" /><path className="tick" pathLength="1" d="m5 12.5 4.5 4.5L19 7.5" /></svg></button>
    <span role="status" className="visually-hidden">{state === "done" ? "Copied" : state === "failed" ? "Copying is blocked in this browser" : ""}</span></>;
}
