import type { PointerEvent } from "react";
import { still } from "./motion";

const turn = (card: HTMLElement, x: number, y: number) => {
  card.style.setProperty("--turn-x", x.toFixed(3));
  card.style.setProperty("--turn-y", y.toFixed(3));
};
/** Drag a card to lean it, let go and it springs back. Text people copy, and controls, keep working as usual. */
export const tilt = {
  onPointerDown(event: PointerEvent<HTMLElement>) {
    if (event.button || still() || (event.target as Element).closest("a, button, table, dd, .pnr")) return;
    const card = event.currentTarget;
    card.setPointerCapture(event.pointerId);
    card.dataset.turning = `${event.clientX},${event.clientY}`;
  },
  onPointerMove(event: PointerEvent<HTMLElement>) {
    const card = event.currentTarget;
    if (!card.dataset.turning) return;
    const [x, y] = card.dataset.turning.split(",").map(Number) as [number, number];
    // The further it leans, the harder it gets.
    const ease = (distance: number, size: number) => Math.tanh(distance / size * 1.6);
    turn(card, ease(event.clientX - x, card.offsetWidth), ease(event.clientY - y, card.offsetHeight));
  },
  onPointerUp: (event: PointerEvent<HTMLElement>) => { delete event.currentTarget.dataset.turning; turn(event.currentTarget, 0, 0); },
  onPointerCancel: (event: PointerEvent<HTMLElement>) => { delete event.currentTarget.dataset.turning; turn(event.currentTarget, 0, 0); },
};
