import { useRef, useState } from "react";
import { createPortal } from "react-dom";
import { api, ApiError, type ClassCode, type Station } from "./api";
import { classes, day, people } from "./format";
import { findStations } from "./stations";
import { Problem, useAction } from "./state";

interface Trip { from: string | null; to: string | null; date: string | null; class: ClassCode | null; passengers: number | null; quota: "TATKAL" | null }

/** "Goa station" is a place people say. The list knows the name on the platform. */
const find = (stations: Station[], place: string) =>
  findStations(stations, place)[0] ?? findStations(stations, place.replace(/\s+(railway station|station|junction|jn)\.?$/i, ""))[0];

/** One sentence fills in the form below it. People check the form, and the ordinary search does the rest. */
export function Ask({ stations, last, onFill }: { stations: Station[]; last: string; onFill: (fields: Record<string, string>) => void }) {
  const [text, setText] = useState("");
  const [note, setNote] = useState<{ filled: string; missed: string[] } | null>(null);
  const { busy, error, run } = useAction();
  // The form can change while the AI reads, so the answer goes to the newest one.
  const fill = useRef(onFill);
  fill.current = onFill;
  const ask = () => void run(async () => {
    setNote(null);
    const trip = await api<Trip>("/v1/ask", { method: "POST", body: { text }, timeout: 45000, token: null }).catch((cause: ApiError) => {
      throw cause.status === 429 ? new ApiError("That was a lot of questions. Wait a minute, or fill in the form yourself.", 429) : cause;
    });
    const fields: Record<string, string> = {}, filled: string[] = [], missed: string[] = [];
    for (const end of ["from", "to"] as const) {
      const place = trip[end];
      if (!place) continue;
      const station = find(stations, place);
      if (station) { fields[end] = station.code; filled.push(`${end} ${station.name}`); }
      else missed.push(`No station is called “${place}”.`);
    }
    if (trip.date && trip.date <= last) { fields.date = trip.date; filled.push(day(trip.date)); }
    else if (trip.date) missed.push(`Booking opens 60 days ahead, so ${day(trip.date)} is too early to search.`);
    if (trip.class) { fields.class = trip.class; filled.push(classes[trip.class]); }
    if (trip.quota) { fields.quota = trip.quota; filled.push("Tatkal"); }
    if (trip.passengers) {
      const most = trip.quota ? 4 : 6, count = Math.min(most, trip.passengers);
      fields.passengers = String(count);
      filled.push(people(count));
      if (count < trip.passengers) missed.push(`One booking takes up to ${most} people.`);
    }
    if (filled.length) fill.current(fields);
    else if (!missed.length) missed.push("That did not sound like a train trip. Say where you start and where you are going.");
    setNote({ filled: filled.join(", "), missed });
  });
  return <div className="ask" data-busy={busy || undefined}>
    {/* The box sits inside the booking form, and a form cannot hold another one. React still passes its events up. */}
    {createPortal(<form id="ask" onSubmit={event => { event.preventDefault(); event.stopPropagation(); ask(); }} />, document.body)}
    <label htmlFor="ask-text">Describe your trip</label>
    <div className="ask-line">
      <input id="ask-text" form="ask" required maxLength={300} autoComplete="off" enterKeyHint="go" value={text}
        placeholder="Delhi to Kolkata tomorrow, 2 people in 3AC" aria-describedby="ask-note" onChange={e => setText(e.target.value)} />
      <button type="submit" form="ask" aria-disabled={busy}>{busy ? "Reading" : "Fill in"}</button>
    </div>
    <p id="ask-note" role="status">
      {busy ? "The AI is reading your trip. This can take a few seconds."
        : note ? <>{note.filled && <>Filled in: {note.filled}. Check it below.</>} {note.missed.join(" ")}</>
        : "Write it in English, Hindi or Hinglish, and AI fills in the form below."}
    </p>
    {error && <Problem error={error} />}
  </div>;
}
