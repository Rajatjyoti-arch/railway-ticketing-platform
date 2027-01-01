import { useEffect, useId, useMemo, useRef, useState, type CSSProperties } from "react";
import type { Station } from "./api";

/** Former names, and names of places whose station is called something else. */
const former: Record<string, string> = {
  bangalore: "bengaluru", mysore: "mysuru", mangalore: "mangaluru", hubli: "hubballi", trivandrum: "thiruvananthapuram",
  allahabad: "prayagraj", gurgaon: "gurugram", bombay: "mumbai", madras: "chennai", calcutta: "kolkata", baroda: "vadodara", poona: "pune",
  vizag: "vishakapatnam", visakhapatnam: "vishakapatnam", kochi: "ernakulam", cochin: "ernakulam", goa: "madgaon", benares: "banaras", dilli: "delhi",
};

/** Where most long-distance trains for a big city stop. By name alone, a suburban station would come first. */
const main: Record<string, string> = { mumbai: "CSMT", kolkata: "HWH", chennai: "MAS", delhi: "NDLS" };

/** The exact code first, then a big city's main station, then names with a word that starts with the text, busiest first. */
export function findStations(stations: Station[], text: string): Station[] {
  const typed = text.trim().toLowerCase();
  const wanted = former[typed] ?? typed;
  if (!wanted) return [];
  const rank = (s: Station) => {
    const name = s.name.toLowerCase();
    // A name and a word inside a name count the same, so New Delhi is found under Delhi.
    return s.code.toLowerCase() === wanted ? 0 : s.code === main[wanted] ? 1 : ` ${name}`.includes(` ${wanted}`) ? 2 : s.code.toLowerCase().startsWith(wanted) ? 4 : 9;
  };
  return stations.map(s => [rank(s), s] as const).filter(([r]) => r < 9)
    .sort((a, b) => a[0] - b[0] || b[1].trains - a[1].trains).slice(0, 8).map(([, s]) => s);
}

export function StationField({ label, stations, value, invalid, onChange }: {
  label: string; stations: Station[]; value: string; invalid: boolean; onChange: (code: string) => void;
}) {
  const id = useId();
  const chosen = stations.find(s => s.code === value);
  const [text, setText] = useState<string | null>(null);
  const [active, setActive] = useState(0);
  const found = useMemo(() => findStations(stations, text ?? ""), [stations, text]);
  const shown = text ?? chosen?.name ?? "";
  const open = text !== null && text.trim() !== "";
  const pick = (station: Station | undefined) => { if (station) onChange(station.code); setText(null); };
  return <div className="station">
    <label htmlFor={id}>{label}</label>
    <input id={id} role="combobox" autoComplete="off" spellCheck={false} aria-expanded={open} aria-autocomplete="list"
      aria-controls={`${id}-list`} aria-activedescendant={open && found[active] ? `${id}-${active}` : undefined}
      // Long names get smaller letters, so the whole name stays in view.
      style={{ "--fit": Math.max(6, shown.length * .56) } as CSSProperties}
      aria-invalid={invalid} value={shown} onFocus={e => e.target.select()}
      onChange={e => { setText(e.target.value); setActive(0); }} onBlur={() => setText(null)}
      onKeyDown={e => {
        if (!open) return;
        if (e.key === "ArrowDown" || e.key === "ArrowUp") {
          e.preventDefault();
          setActive(n => Math.max(0, Math.min(found.length - 1, n + (e.key === "ArrowDown" ? 1 : -1))));
        } else if (e.key === "Enter") { e.preventDefault(); pick(found[active]); }
        else if (e.key === "Escape") setText(null);
      }} />
    <span className="code">{value}</span>
    <ul id={`${id}-list`} role="listbox" aria-label={`${label} stations`} hidden={!open}>
      {found.map((s, i) => <li key={s.code} id={`${id}-${i}`} role="option" aria-selected={i === active}
        onPointerDown={e => { e.preventDefault(); pick(s); }}>
        <b>{s.name}</b><span>{s.code}{s.state && `, ${s.state}`}</span></li>)}
    </ul>
    <p className="visually-hidden" role="status">{open && (found.length ? `${found.length} stations found` : "No station found")}</p>
    {open && !found.length && <p className="none" aria-hidden="true">No station has that name or code.</p>}
  </div>;
}

/* Every station at its real position. Together they draw the country. */
const WEST = 68, NORTH = 37.2, SHRINK = Math.cos(22 * Math.PI / 180);
const WIDTH = (97.6 - WEST) * SHRINK, HEIGHT = NORTH - 7.8;

export function NetworkMap({ stations, from, to }: { stations: Station[]; from: string; to: string }) {
  const canvas = useRef<HTMLCanvasElement>(null);
  useEffect(() => {
    const element = canvas.current!;
    const draw = () => {
      const box = element.getBoundingClientRect(), sharp = devicePixelRatio || 1;
      element.width = box.width * sharp;
      element.height = box.height * sharp;
      const pen = element.getContext("2d")!;
      const scale = Math.min(box.width / WIDTH, box.height / HEIGHT);
      const left = (box.width - WIDTH * scale) / 2, top = (box.height - HEIGHT * scale) / 2;
      const place = (s: Station): [number, number] =>
        [left + (s.longitude! - WEST) * SHRINK * scale, top + (NORTH - s.latitude!) * scale];
      pen.scale(sharp, sharp);
      pen.fillStyle = "#8fb4e0";
      for (const s of stations) if (s.latitude) { const [x, y] = place(s); pen.fillRect(x - .6, y - .6, 1.3, 1.3); }
      const ends = [from, to].map(code => stations.find(s => s.code === code && s.latitude));
      if (!ends[0] || !ends[1] || from === to) return;
      const [a, b] = [place(ends[0]), place(ends[1])];
      const bend = Math.hypot(b[0] - a[0], b[1] - a[1]) * .16;
      pen.strokeStyle = pen.fillStyle = "#ffcb05";
      pen.lineWidth = 3;
      pen.lineCap = "round";
      pen.beginPath();
      pen.moveTo(...a);
      pen.quadraticCurveTo((a[0] + b[0]) / 2, (a[1] + b[1]) / 2 - bend, ...b);
      pen.stroke();
      pen.font = '650 15px "Hanken Grotesk Variable", sans-serif';
      for (const [i, point] of [a, b].entries()) {
        pen.beginPath();
        pen.arc(...point, 6, 0, 7);
        pen.fill();
        const name = ends[i]!.name, width = pen.measureText(name).width;
        const x = Math.max(4, Math.min(box.width - width - 4, point[0] - width / 2));
        const above = point[1] <= (i ? a : b)[1];
        pen.save();
        pen.strokeStyle = "#0f2d55";
        pen.lineWidth = 5;
        pen.strokeText(name, x, point[1] + (above ? -13 : 24));
        pen.fillStyle = "#fff";
        pen.fillText(name, x, point[1] + (above ? -13 : 24));
        pen.restore();
      }
    };
    draw();
    void document.fonts.ready.then(draw);
    const watch = new ResizeObserver(draw);
    watch.observe(element);
    return () => watch.disconnect();
  }, [stations, from, to]);
  return <canvas ref={canvas} className="network" role="img" aria-label="Map of India drawn from its railway stations, with your journey marked" />;
}
