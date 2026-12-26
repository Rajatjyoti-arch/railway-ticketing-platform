import { useState } from "react";

/** A heart that stretches when a route is saved, and lets out a small breath when it is not. */
export function Heart({ on, name, onChange }: { on: boolean; name: string; onChange: (on: boolean) => void }) {
  // Only a press moves it. A route that was already saved stays still.
  const [pressed, setPressed] = useState(false);
  return <button type="button" className="heart" aria-pressed={on} aria-label={name} data-pressed={pressed || undefined}
    onClick={() => { setPressed(true); onChange(!on); }}>
    <svg viewBox="0 0 24 24" aria-hidden="true"><path d="M12 20.3C6.4 16.4 3 13.2 3 9.2A4.7 4.7 0 0 1 7.7 4.5c1.8 0 3.3.9 4.3 2.4 1-1.5 2.5-2.4 4.3-2.4A4.7 4.7 0 0 1 21 9.2c0 4-3.4 7.2-9 11.1z" /></svg></button>;
}
