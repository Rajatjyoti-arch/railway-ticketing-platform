import { useRef, useState } from "react";

/** A round button that unrolls into a search box, and rolls up again when it is left empty. */
export function UnrollSearch({ label, value, onChange }: { label: string; value: string; onChange: (value: string) => void }) {
  const [open, setOpen] = useState(false);
  const field = useRef<HTMLInputElement>(null);
  const shown = open || value !== "";
  return <search className="unroll" data-open={shown || undefined}>
    <button type="button" aria-label={shown ? `Close ${label.toLowerCase()}` : label} aria-expanded={shown}
      // Keep the box from rolling up between the press and the click.
      onPointerDown={event => event.preventDefault()}
      onClick={() => { if (shown) { onChange(""); setOpen(false); } else { setOpen(true); requestAnimationFrame(() => field.current?.focus()); } }}>
      <svg viewBox="0 0 24 24" aria-hidden="true"><circle cx="10.5" cy="10.5" r="6.5" /><path d="m15.5 15.5 5 5" /><path className="cross" d="m6 6 12 12M18 6 6 18" /></svg></button>
    <input ref={field} type="text" inputMode="search" enterKeyHint="search" autoComplete="off" aria-label={label} placeholder="Station, train or PNR" value={value} disabled={!shown}
      onChange={event => onChange(event.target.value)} onBlur={() => { if (!value) setOpen(false); }}
      onKeyDown={event => { if (event.key === "Escape") { onChange(""); setOpen(false); } }} />
  </search>;
}
