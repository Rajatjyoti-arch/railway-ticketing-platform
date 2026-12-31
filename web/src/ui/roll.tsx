import { useState } from "react";

/** Only the figures that changed roll, the way a departure board turns. */
export function Roll({ children: text }: { children: string }) {
  const [now, setNow] = useState({ text, before: text, turn: 0 });
  if (now.text !== text) setNow({ text, before: now.text, turn: now.turn + 1 });
  if (!now.turn) return text;
  // Compare from the right, so that units stay under units.
  const shift = now.before.length - now.text.length;
  return <span className="roll"><span className="visually-hidden">{now.text}</span><span aria-hidden="true">{[...now.text].map((figure, i) => {
    const old = now.before[i + shift] ?? "";
    return old === figure ? <i key={i}>{figure}</i> : <i key={`${i}-${now.turn}`} className="rolls"><em data-old={old}>{figure}</em></i>;
  })}</span></span>;
}
