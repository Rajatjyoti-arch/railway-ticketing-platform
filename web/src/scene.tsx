import { useEffect, useRef, useState, type ReactNode } from "react";
import type { ClassCode, Station } from "./api";

type Kinds = {
  network: { stations: Station[]; from: string; to: string };
  coach: { kind: ClassCode; mine: { number: number; text: string }[] };
};

/** A 3D picture. Its code loads after the page, and a browser without 3D gets `instead`. */
export function Scene<K extends keyof Kinds>({ kind, show, label, className, instead = null }: {
  kind: K; show: Kinds[K]; label?: string; className?: string; instead?: ReactNode;
}) {
  const host = useRef<HTMLDivElement>(null), shown = useRef<{ change(next: Kinds[K]): void; close(): void } | null>(null);
  const latest = useRef(show);
  const [failed, setFailed] = useState(false);
  useEffect(() => {
    let here = true;
    // Wait until the picture is nearly on screen. The code and the drawing are not small.
    const near = new IntersectionObserver(([entry]) => {
      if (!entry!.isIntersecting) return;
      near.disconnect();
      void import("./scene/index").then(scenes => {
        if (here) shown.current = scenes.open(kind, host.current!, latest.current, () => setFailed(true));
      }).catch(() => { if (here) setFailed(true); });
    }, { rootMargin: "500px" });
    near.observe(host.current!);
    return () => { here = false; near.disconnect(); shown.current?.close(); shown.current = null; };
  }, [kind]);
  // Callers build the value afresh each time, so compare what it says.
  const says = JSON.stringify(kind === "network" ? { ...show as Kinds["network"], stations: 0 } : show);
  const first = useRef(says);
  useEffect(() => {
    latest.current = show;
    if (first.current !== says) { first.current = says; shown.current?.change(show); }
  }, [says]);
  if (failed) return instead;
  return <div ref={host} className={`scene ${className ?? ""}`} {...(label ? { role: "img", "aria-label": label } : { "aria-hidden": true })} />;
}

/** The coach with its near side cut away, and the passenger's places lit. */
export function Coach({ kind, seats, names }: { kind: ClassCode; seats: number[]; names?: string[] }) {
  const coaches = [...new Set(seats.map(s => Math.floor(s / 1000)))];
  const [chosen, setChosen] = useState<number | null>(null);
  const coach = chosen !== null && coaches.includes(chosen) ? chosen : coaches[0];
  const mine = seats.map((seat, i) => ({ seat, number: seat % 1000, name: names?.[i]?.split(" ")[0] }))
    .filter(({ seat }) => Math.floor(seat / 1000) === coach);
  return <section className="coach no-print">
    <h2>{mine.length ? "Where you will sit" : "Inside your coach"}</h2>
    {coaches.length > 1 && <div className="actions">{coaches.map(c => <button key={c} type="button" aria-pressed={c === coach} onClick={() => setChosen(c)}>Coach {coachName(c)}</button>)}</div>}
    <Scene kind="coach" show={{ kind, mine: mine.map(({ number, name }) => ({ number, text: name ? `${number} ${name}` : String(number) })) }}
      label={mine.length ? `The coach in 3D, with ${mine.map(m => m.number).join(", ")} lit up` : "The seats in this class in 3D"} />
    <p className="hint">Drag to look around. Real coaches vary a little.</p>
  </section>;
}
const coachName = (c: number) => `${"SBMAHCEDF"[Math.floor(c / 100) - 1] ?? ""}${c % 100}`;
