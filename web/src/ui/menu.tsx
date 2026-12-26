import { useEffect, useId, useRef, useState, type CSSProperties, type ReactNode } from "react";

/** A panel that grows out of the button that opens it, and shrinks back into it. */
export function Menu({ label, name, children }: { label: ReactNode; name: string; children: ReactNode }) {
  const id = useId();
  const [open, setOpen] = useState(false);
  const [from, setFrom] = useState([0, 0]);
  const box = useRef<HTMLDivElement>(null), button = useRef<HTMLButtonElement>(null);
  useEffect(() => {
    if (!open) return;
    const outside = (event: Event) => { if (!box.current?.contains(event.target as Node)) setOpen(false); };
    const escape = (event: KeyboardEvent) => { if (event.key === "Escape") { setOpen(false); button.current?.focus(); } };
    document.addEventListener("pointerdown", outside);
    document.addEventListener("focusin", outside);
    document.addEventListener("keydown", escape);
    return () => { document.removeEventListener("pointerdown", outside); document.removeEventListener("focusin", outside); document.removeEventListener("keydown", escape); };
  }, [open]);
  return <div className="menu" ref={box} data-open={open || undefined}>
    <button type="button" ref={button} aria-expanded={open} aria-controls={id} aria-label={name}
      onClick={() => { setFrom([button.current!.offsetWidth, button.current!.offsetHeight]); setOpen(!open); }}>{label}</button>
    {/* Choosing anything inside closes it. */}
    <div className="menu-shade"><div id={id} className="menu-panel" style={{ "--w": `${from[0]}px`, "--h": `${from[1]}px` } as CSSProperties}
      onClick={event => { if ((event.target as Element).closest("a, button")) setOpen(false); }}>{children}</div></div>
  </div>;
}
