import { useEffect, useState } from "react";
import { api, ApiError, availability, inTurn, type Availability, type ClassCode, type Journey, type Quota } from "./api";
import { classes, day, duration, isoDay, people, quotas, rupees, time } from "./format";
import { NetworkMap, StationField } from "./stations";
import { Scene } from "./scene";
import { go, Arrival, Problem, useAction, usePath, useSite } from "./state";

export interface Choice { journey: Journey; class: ClassCode; quota: Quota; passengers: number; seats: Availability; from: string; to: string }
export const choice = {
  get: () => JSON.parse(sessionStorage.getItem("choice") ?? "null") as Choice | null,
  set: (value: Choice) => sessionStorage.setItem("choice", JSON.stringify(value)),
};
type Row = { journey: Journey; seats: Availability | null };
const DAY = 86400000;

export function Search() {
  const { stations, config } = useSite();
  const path = usePath();
  const query = new URLSearchParams(path.split("?")[1]);
  const code = (key: string, fallback: string) => {
    const wanted = query.get(key);
    return stations.some(s => s.code === wanted) ? wanted! : stations.some(s => s.code === fallback) ? fallback : stations[0]?.code ?? "";
  };
  const from = code("from", "NDLS"), to = code("to", "HWH");
  const today = isoDay(Date.now()), last = isoDay(Date.now() + 60 * DAY);
  const asked = query.get("date") ?? "";
  const date = /^\d{4}-\d\d-\d\d$/.test(asked) && asked >= today && asked <= last ? asked : isoDay(Date.now() + DAY);
  const travelClass = (query.get("class") ?? "") in classes ? query.get("class") as ClassCode : "SL";
  const quota: Quota = query.get("quota") === "TATKAL" ? "TATKAL" : "GENERAL";
  const most = quota === "TATKAL" ? 4 : 6;
  const passengers = Math.min(most, Math.max(1, Number.parseInt(query.get("passengers") ?? "1") || 1));
  const same = from === to;
  // A handful of demo stations would not draw a country.
  const mapped = stations.length > 1000;

  // Results belong to one search. Trains from the previous one must never appear,
  // even for a moment, under the new stations or date.
  const asking = [from, to, date, travelClass, quota].join();
  const [found, setFound] = useState<{ asking: string; rows: Row[] } | null>(null);
  const rows = found?.asking === asking ? found.rows : null;
  const [error, setError] = useState<ApiError | null>(null);
  const [attempt, setAttempt] = useState(0);
  useEffect(() => {
    setFound(null);
    if (!from || !to || same) return;
    // A slow answer for an earlier search must never replace a newer one.
    let current = true;
    setError(null);
    (async () => {
      const journeys: Journey[] = [];
      let after: string | null = null;
      do {
        const page: { journeys: Journey[]; next_after: string | null } =
          await api(`/v1/search?${new URLSearchParams({ from, to, origin_date: date, ...(after && { after }) })}`);
        journeys.push(...page.journeys);
        after = page.next_after;
      } while (after && journeys.length < 200);
      const open = journeys.filter(j => j.departure_at && j.destination_at && j.fares[travelClass]?.[quota]);
      open.sort((a, b) => a.departure_at!.localeCompare(b.departure_at!));
      const checked = await inTurn(open, async journey => ({
        journey, seats: await availability(journey, travelClass, quota).catch(() => null),
      }));
      if (current) setFound({ asking, rows: checked });
    })().catch((cause: ApiError) => { if (current) setError(cause); });
    return () => { current = false; };
  }, [from, to, date, travelClass, quota, same, attempt, asking]);

  const update = (changes: Record<string, string>) => go(`/?${new URLSearchParams({
    from, to, date, class: travelClass, quota, passengers: String(passengers), ...changes,
  })}`, true);
  const station = (value: string) => stations.find(s => s.code === value)?.name ?? value;

  return <>
    <search className="board">
      <div className="board-row mapped">
      <div className="board-face">
        <h1 className="visually-hidden">Find a train</h1>
        <div className="board-names">
          <StationField label="From" stations={stations} value={from} invalid={same} onChange={value => update({ from: value })} />
          <button type="button" className="swap" onClick={() => update({ from: to, to: from })} aria-label="Swap stations">
            <svg viewBox="0 0 24 24" aria-hidden="true"><path d="M4 8h14m-4-4 4 4-4 4M20 16H6m4 4-4-4 4-4" /></svg>
          </button>
          <StationField label="To" stations={stations} value={to} invalid={same} onChange={value => update({ to: value })} />
        </div>
        <div className="board-details">
          <label><span>Travel date</span>
            <input type="date" value={date} min={today} max={last} required onChange={e => { if (e.target.validity.valid && e.target.value) update({ date: e.target.value }); }} />
          </label>
          <label><span>Class</span>
            <select value={travelClass} onChange={e => update({ class: e.target.value })}>
              {Object.entries(classes).map(([value, name]) => <option key={value} value={value}>{name}</option>)}
            </select>
          </label>
          <label><span>Passengers</span>
            <select value={passengers} onChange={e => update({ passengers: e.target.value })}>
              {Array.from({ length: most }, (_, i) => <option key={i} value={i + 1}>{i + 1}</option>)}
            </select>
          </label>
          <fieldset><legend>Quota</legend>
            {(["GENERAL", "TATKAL"] as const).map(value => <label key={value}>
              <input type="radio" name="quota" checked={quota === value} onChange={() => update({ quota: value })} />{quotas[value]}
            </label>)}
          </fieldset>
        </div>
      </div>
      {mapped ? <Scene kind="network" className="world" show={{ stations, from, to }}
          label="India in 3D, drawn from its railway stations. Busier stations are taller, and a train runs your journey."
          instead={<NetworkMap stations={stations} from={from} to={to} />} />
        : <Scene kind="platform" className="world" show={from + to} />}
      </div>
    </search>

    <section className="page" aria-label="Trains">
      {same ? <p className="empty">Choose two different stations to see trains.</p> : <>
        <div className="results-head">
          <h2>{station(from)} to {station(to)}</h2>
          <p role="status">{error ? "Trains could not be loaded" : !rows ? "Checking seats" : `${rows.length} ${rows.length === 1 ? "train" : "trains"} on ${day(`${date}T12:00:00+05:30`)}`}</p>
        </div>
        <Problem error={error}><button type="button" onClick={() => setAttempt(n => n + 1)}>Search again</button></Problem>
        {rows?.length === 0 && <p className="empty">No {classes[travelClass]} trains run on this date. Try another date or class.
          {config?.demo && " The demo timetable covers the next seven days."}</p>}
        {!rows && !error && <div className="loading" aria-hidden="true"><i /><i /><i /></div>}
        {rows && rows.length > 0 && <Timetable rows={rows} date={date} travelClass={travelClass} quota={quota}
          passengers={passengers} from={from} to={to} onRetry={() => setAttempt(n => n + 1)}
          onClass={value => update({ class: value })} />}
        {rows && !config?.demo && <Unreserved key={`${from}${to}${date}`} from={from} to={to} date={date} />}
      </>}
    </section>
  </>;
}

/** All trains share one clock, so an overnight journey visibly crosses midnight. */
function Timetable({ rows, date, travelClass, quota, passengers, from, to, onRetry, onClass }: {
  rows: Row[]; date: string; travelClass: ClassCode; quota: Quota; passengers: number; from: string; to: string; onRetry: () => void;
  onClass: (value: ClassCode) => void;
}) {
  const midnight = Date.parse(`${date}T00:00:00+05:30`);
  const latest = Math.max(...rows.map(r => Date.parse(r.journey.destination_at!)));
  const hours = Math.max(24, Math.ceil((latest - midnight) / 3600000 / 6) * 6);
  const place = (at: number) => `${(at - midnight) / 36000 / hours}%`;
  const step = hours > 48 ? 24 : hours > 24 ? 12 : 6;
  const ticks = Array.from({ length: hours / step }, (_, i) => i * step);
  const choose = (row: Row) => {
    choice.set({ journey: row.journey, class: travelClass, quota, passengers, seats: row.seats!, from, to });
    go("/book");
  };
  return <div className="timetable">
    <div className="clock" aria-hidden="true">
      <div>{ticks.map(hour => <span key={hour} style={{ left: `${hour / hours * 100}%` }} className={hour % 24 ? "" : "midnight"}>
        {hour % 24 ? `${hour % 24}:00` : day(midnight + hour * 3600000)}</span>)}</div>
    </div>
    <ul>{rows.map(row => {
      const { journey, seats } = row;
      const leaves = journey.departure_at!, arrives = journey.destination_at!;
      const opens = quota === "TATKAL" ? journey.tatkal_opens[travelClass] : undefined;
      const noQuota = quota === "TATKAL" && !opens;
      const early = opens !== undefined && Date.parse(opens) > Date.now();
      const gone = Date.parse(leaves) <= Date.now();
      const wait = seats && (seats.waitlist_required || seats.available_seats < passengers);
      const later = isoDay(arrives) !== isoDay(leaves);
      const name = journey.service_name ?? journey.service_code;
      const others = (Object.entries(journey.fares) as [ClassCode, Record<Quota, number>][])
        .filter(([code, fare]) => code !== travelClass && fare[quota]).sort((a, b) => a[1][quota] - b[1][quota]);
      return <li key={journey.run_id}>
        <div className="train"><h3>{name}</h3><p>{journey.service_code}{journey.gated && <span>Opens through a waiting room</span>}</p></div>
        <div className="run">
          <p className="times"><b>{time(leaves)}</b><span>{duration(leaves, arrives)}</span>
            <b>{time(arrives)}{later && <small> {day(arrives)}</small>}</b></p>
          <div className="line" aria-hidden="true">
            {ticks.filter(h => h && h % 24 === 0).map(h => <s key={h} style={{ left: `${h / hours * 100}%` }} />)}
            <i style={{ left: place(Date.parse(leaves)), right: `calc(100% - ${place(Date.parse(arrives))})` }} />
          </div>
          {others.length > 0 && <div className="others"><span>Also</span>{others.map(([code, fare]) =>
            <button type="button" key={code} onClick={() => onClass(code)} aria-label={`${code} ${rupees(fare[quota] * passengers)}, show ${classes[code]} on this date`}>
              {code} <b>{rupees(fare[quota] * passengers)}</b></button>)}</div>}
        </div>
        <div className="offer">
          <p><b>{rupees(journey.fares[travelClass]![quota] * passengers)}</b><span>for {people(passengers)}</span></p>
          {gone ? <p className="note">Departed</p> : noQuota ? <p className="note">No Tatkal quota on this train</p>
            : early ? <p className="note">Tatkal opens {day(opens)} at {time(opens)}</p>
            : !seats ? <><p className="note">Seats not checked</p><button type="button" onClick={onRetry} aria-label={`Check seats on ${name} again`}>Check again</button></>
            : <><p className={wait ? "seats wait" : seats.available_seats < 7 ? "seats few" : "seats"}>
                {seats.waitlist_required ? "People are waiting for seats" : seats.available_seats === 0 ? "Full"
                  : `${seats.available_seats} ${seats.available_seats === 1 ? "seat" : "seats"} left`}</p>
              <button type="button" className={wait ? "" : "primary"} onClick={() => choose(row)}
                aria-label={`${wait ? "Join waitlist for" : "Choose"} ${name}`}>{wait ? "Join waitlist" : "Choose"}</button></>}
        </div>
      </li>;
    })}</ul>
  </div>;
}

/** Tickets for these trains are sold only at stations, so they load when asked for. */
function Unreserved({ from, to, date }: { from: string; to: string; date: string }) {
  const [trains, setTrains] = useState<Journey[] | null>(null);
  const { busy, error, run } = useAction();
  const load = () => void run(async () => {
    const found: Journey[] = [];
    let after: string | null = null;
    do {
      const page: { journeys: Journey[]; next_after: string | null } = await api(`/v1/search?${new URLSearchParams({
        from, to, origin_date: date, unreserved: "true", ...(after && { after }) })}`);
      found.push(...page.journeys);
      after = page.next_after;
    } while (after);
    setTrains(found.sort((a, b) => a.departure_at!.localeCompare(b.departure_at!)));
  });
  return <section className="unreserved"><h2>Local and passenger trains</h2>
    <p>These trains have no reserved seats. Buy a ticket at the station.</p>
    <Problem error={error} />
    {!trains ? <button type="button" disabled={busy} onClick={load}>Show local and passenger trains</button>
      : trains.length === 0 ? <p>None run between these stations on this date.</p>
      : <div className="scroll" tabIndex={0} role="region" aria-label="Local and passenger trains"><table><thead><tr><th scope="col">Train</th><th scope="col">Leaves</th><th scope="col">Arrives</th></tr></thead>
        <tbody>{trains.map(t => <tr key={t.run_id}><td>{t.service_name} <span>{t.service_code}</span></td>
          <td>{time(t.departure_at!)}</td><td>{time(t.destination_at!)}</td></tr>)}</tbody></table></div>}
  </section>;
}

export function NotFound() {
  return <div className="page narrow"><Arrival page="Page not found">This page does not exist</Arrival>
    <p>The address may be mistyped, or the page may have moved.</p>
    <button type="button" className="primary" onClick={() => go("/")}>Find a train</button></div>;
}
