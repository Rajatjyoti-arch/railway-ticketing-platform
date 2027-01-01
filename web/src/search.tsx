import { useEffect, useRef, useState, type CSSProperties } from "react";
import { api, ApiError, availability, inTurn, type Availability, type ClassCode, type Journey, type Quota, type Station } from "./api";
import { classes, day, duration, isoDay, people, quotas, rupees, time } from "./format";
import { Ask } from "./ask";
import { NetworkMap, StationField } from "./stations";
import popular from "./popular.json";
import { Film } from "./film";
import { Scene } from "./scene";
import bridge1 from "./pictures/bridge-1344.avif";
import bridge2 from "./pictures/bridge-1920.avif";
import window1 from "./pictures/window-1344.avif";
import window2 from "./pictures/window-1920.avif";
import { useGlide } from "./ui/glide";
import { useSaved } from "./saved";
import { Handoff } from "./ui/handoff";
import { Heart } from "./ui/heart";
import { still } from "./ui/motion";
import { Roll } from "./ui/roll";
import { go, Link, Problem, useAction, useHead, usePath, useSite } from "./state";

export interface Choice { journey: Journey; class: ClassCode; quota: Quota; passengers: number; seats: Availability; from: string; to: string }
export const choice = {
  get: () => JSON.parse(sessionStorage.getItem("choice") ?? "null") as Choice | null,
  set: (value: Choice) => sessionStorage.setItem("choice", JSON.stringify(value)),
};
type Row = { journey: Journey; seats: Availability | null };
const DAY = 86400000;
/** A readable address for one route, which people can share and search engines can list. */
const slug = (name: string, code: string) => `${name.toLowerCase().replace(/[^a-z0-9]+/g, "-")}-${code.toLowerCase()}`;
const ends = (path: string) => /^\/trains\/(?:[a-z0-9-]+-)?([a-z0-9]+)\/(?:[a-z0-9-]+-)?([a-z0-9]+)$/.exec(path)?.slice(1).map(code => code.toUpperCase());
/** A route needs two different stations that exist. The server answers 404 for the same addresses. */
export const isNowhere = (path: string, stations: Station[]) => {
  const route = ends(path);
  return !!route && stations.length > 0 && (route[0] === route[1] || !route.every(code => stations.some(s => s.code === code)));
};
export const isSearch = (path: string) => path === "/" || path === "/search" || ends(path) !== undefined;

export function Search() {
  const { stations, config, ready, profile } = useSite();
  const { routes: saved, save } = useSaved(profile?.account_id);
  const path = usePath(), [page, asks] = path.split("?") as [string, string?];
  const query = new URLSearchParams(asks), route = ends(page);
  if (route) { query.set("from", route[0]!); query.set("to", route[1]!); }
  // The opening film belongs to the bare home page. Everyone who came to search starts at the panel.
  const [failed, setFailed] = useState(false), [calm] = useState(still);
  const film = path === "/" && !failed && !calm;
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
  const same = from !== "" && from === to;
  // A handful of demo stations would not draw a country.
  const mapped = stations.length > 1000;

  // Results belong to one search. Trains from the previous one must never appear,
  // even for a moment, under the new stations or date.
  const asking = [from, to, date, travelClass, quota].join();
  const [found, setFound] = useState<{ asking: string; rows: Row[] } | null>(null);
  const rows = found?.asking === asking ? found.rows : null;
  const [error, setError] = useState<ApiError | null>(null);
  const [attempt, setAttempt] = useState(0);
  const [checking, setChecking] = useState(0);
  useEffect(() => {
    setFound(null);
    setChecking(0);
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
      }), done => { if (current) setChecking(done); });
      if (current) setFound({ asking, rows: checked });
    })().catch((cause: ApiError) => { if (current) setError(cause); });
    return () => { current = false; };
  }, [from, to, date, travelClass, quota, same, attempt, asking]);

  const update = (changes: Record<string, string>) => go(`/search?${new URLSearchParams({
    from, to, date, class: travelClass, quota, passengers: String(passengers), ...changes,
  })}`, true, !film);
  const station = (value: string) => stations.find(s => s.code === value)?.name ?? value;

  const [swaps, setSwaps] = useState(0);
  const quotaSwitch = useGlide<HTMLDivElement>("label:has(:checked)", true);
  const panel = useRef<HTMLDivElement>(null), results = useRef<HTMLHeadingElement>(null);
  const reveal = () => {
    if (film) update({});
    requestAnimationFrame(() => { results.current?.focus({ preventScroll: true }); results.current?.scrollIntoView({ behavior: calm ? "auto" : "smooth" }); });
  };
  const known = route && !same && from === route[0] && to === route[1];
  const line = "See live seats, hold them for your group and manage your trip. A test project: its tickets are not valid for travel.";
  useHead(known ? `${station(from)} to ${station(to)} trains` : page === "/" ? "Book train seats across India" : "Find a train", known
    ? { address: page, description: `Trains from ${station(from)} to ${station(to)}: times, classes, fares and running days. ${line}` }
    : { address: page === "/" ? "/" : "/search", description: `Search trains between Indian stations. ${line}` });
  const title = known ? `${station(from)} to ${station(to)} trains` : "Find a train";

  return <>
    <div className={film ? "film" : "film docked"}>
      <div className="film-pin"><div className="film-stage">
        {film ? <Film onFail={() => setFailed(true)} />
          : <img className="film-seat" src={window2} srcSet={`${window1} 1344w, ${window2} 1920w`} sizes="max(100vw, 60rem)" alt="" />}
        {film && <div className="film-title"><h1>Take your seat.</h1>
          <p>Real stations, real trains and live seats, from search to ticket.</p>
          <button type="button" className="primary" onClick={() => panel.current?.scrollIntoView({ behavior: "smooth" })}>Book a train</button></div>}
        {film && <p className="film-line" aria-hidden="true">Step aboard.</p>}
      </div></div>
      <div className="film-run" />
      <div className="film-end" ref={panel}>
      <search><form className="glass" onSubmit={event => { event.preventDefault(); reveal(); }}>
        {film ? <h2>Where to?</h2> : <h1>{title}</h1>}
        {config?.assistant && <Ask stations={stations} last={last} onFill={update}
          form={{ from, to, date, class: travelClass, quota, passengers: String(passengers) }} />}
        <div className="glass-names">
          <StationField label="From" stations={stations} value={from} invalid={same} onChange={value => update({ from: value })} />
          <button type="button" className="swap" onClick={() => { setSwaps(n => n + 1); update({ from: to, to: from }); }} aria-label="Swap stations">
            <svg viewBox="0 0 24 24" aria-hidden="true" style={{ rotate: `${swaps * 180}deg` }}><path d="M4 8h14m-4-4 4 4-4 4M20 16H6m4 4-4-4 4-4" /></svg>
          </button>
          <StationField label="To" stations={stations} value={to} invalid={same} onChange={value => update({ to: value })} />
        </div>
        <div className="glass-details">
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
          <fieldset><legend>Quota</legend><div className="switch" ref={quotaSwitch}>
            {(["GENERAL", "TATKAL"] as const).map(value => <label key={value}>
              <input type="radio" name="quota" checked={quota === value} onChange={() => update({ quota: value })} /><span>{quotas[value]}</span>
            </label>)}</div>
          </fieldset>
        </div>
        <button className="primary fills" data-busy={(!rows && !error && !same) || undefined} style={{ "--done": checking } as CSSProperties}><span>Show trains</span></button>
      </form></search>
      </div>
    </div>

    <section className="page" aria-label="Trains">
      {same ? <p className="empty">Choose two different stations to see trains.</p> : <>
        <div className="results-head">
          <div className="results-name"><h2 ref={results} tabIndex={-1}>{ready && from ? `${station(from)} to ${station(to)}` : "Trains"}</h2>
            {ready && from && <Heart key={from + to} on={saved.some(r => r[0] === from && r[1] === to)} name={`Save ${station(from)} to ${station(to)}`} onChange={on => save([from, to], on)} />}</div>
          <p role="status">{error ? "Trains could not be loaded" : !rows ? "Checking seats" : `${rows.length} ${rows.length === 1 ? "train" : "trains"} on ${day(`${date}T12:00:00+05:30`)}`}</p>
        </div>
        <Problem error={error}><button type="button" onClick={() => setAttempt(n => n + 1)}>Search again</button></Problem>
        {rows?.length === 0 && <p className="empty">No {classes[travelClass]} trains run on this date. Try another date or class.
          {config?.demo && " The demo timetable covers the next seven days."}</p>}
        {!error && rows?.length !== 0 && <Handoff kind="trains" ready={rows !== null}>{rows && <Timetable rows={rows} date={date} travelClass={travelClass} quota={quota}
          passengers={passengers} from={from} to={to} onRetry={() => setAttempt(n => n + 1)}
          onClass={value => update({ class: value })} />}</Handoff>}
        {rows && !config?.demo && <Unreserved key={`${from}${to}${date}`} from={from} to={to} date={date} />}
      </>}
      {mapped && !same && <section className="map"><h2>Your route across India</h2>
        <Scene kind="network" show={{ stations, from, to }}
          label="India in 3D, drawn from its railway stations. Busier stations are taller, and a train runs your journey."
          instead={<NetworkMap stations={stations} from={from} to={to} />} /></section>}
      {ready && saved.some(r => r.every(c => stations.some(s => s.code === c))) && <nav className="popular saved" aria-labelledby="saved"><h2 id="saved">Saved routes</h2>
        <ul>{saved.filter(r => r.every(c => stations.some(s => s.code === c))).map(([a, b]) => <li key={a + b}><Link href={`/trains/${slug(station(a), a)}/${slug(station(b), b)}`}>{station(a)} to {station(b)}</Link></li>)}</ul>
        <p className="hint">Kept on this device only.</p></nav>}
      {ready && <Popular known={code => stations.some(s => s.code === code)} />}
    </section>
  </>;
}

function Popular({ known }: { known: (code: string) => boolean }) {
  const routes = popular.filter(([from, , to]) => known(from!) && known(to!));
  return routes.length > 0 && <nav className="popular" aria-labelledby="popular">
    <img src={bridge2} srcSet={`${bridge1} 1344w, ${bridge2} 1920w`} sizes="min(100vw, 74rem)" width="1920" height="1080" alt="An orange and grey train crossing a river bridge between hills" loading="lazy" />
    <h2 id="popular">Popular routes</h2>
    <ul>{routes.map(([from, a, to, b]) => <li key={from! + to}><Link href={`/trains/${slug(a!, from!)}/${slug(b!, to!)}`}>{a} to {b}</Link></li>)}</ul></nav>;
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
          <p><b><Roll>{rupees(journey.fares[travelClass]![quota] * passengers)}</Roll></b><span>for {people(passengers)}</span></p>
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
