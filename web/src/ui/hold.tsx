import { useEffect, useRef, useState } from "react";

const HOLD = 900;

/** For steps that cannot be undone. A finger or mouse must hold; Enter, Space and a plain second button work too. */
export function HoldButton({ action, onDone, disabled }: { action: string; onDone: () => void; disabled?: boolean }) {
  const [holding, setHolding] = useState(false);
  const [short, setShort] = useState(false);
  const timer = useRef<ReturnType<typeof setTimeout>>(undefined);
  const stop = () => { clearTimeout(timer.current); setHolding(false); };
  useEffect(() => () => clearTimeout(timer.current), []);
  const plain = action[0]!.toLowerCase() + action.slice(1);
  return <>
    <button type="button" className="danger hold" data-holding={holding || undefined} disabled={disabled}
      onPointerDown={event => {
        if (event.button) return;
        setHolding(true);
        timer.current = setTimeout(() => { setHolding(false); setShort(false); navigator.vibrate?.(25); onDone(); }, HOLD);
      }}
      onPointerUp={() => { if (holding) { stop(); setShort(true); } }}
      onPointerLeave={stop} onPointerCancel={stop} onContextMenu={event => event.preventDefault()}
      // A keyboard press arrives as a click that no pointer made.
      onClick={event => { if (event.detail === 0) onDone(); }}><span>Hold to {plain}</span></button>
    {short && <button type="button" className="quiet" disabled={disabled} onClick={onDone}>{action} without holding</button>}
  </>;
}
