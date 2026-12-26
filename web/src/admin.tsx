import { useCallback, useEffect, useState } from "react";
import { api, type ApiError, type ClassCode } from "./api";
import { classes, day, isoDay, rupees } from "./format";
import { Bones, Status } from "./pages";
import { PageTitle, Problem, useAction, useSite } from "./state";
import { SignInFirst } from "./trips";

interface Overview {
  trains: { run_id: string; service_code: string; service_name: string | null; origin_date: string; seats: number; confirmed: number; held: number; waiting: number }[];
  reviews: { booking_id: string; amount_minor: number; created_at: string }[];
  paid_minor: number; refunds_pending: number;
}
type Fare = { base_minor: number; per_km_minor: number; tatkal_percent: number };

export function Admin() {
  const { profile } = useSite();
  if (!profile) return <SignInFirst next="/admin" />;
  if (!profile.is_admin) return <Status art="signal" page="Administration" title="Administrators only">
    <p>Sign in with an administrator account to manage trains and fares.</p></Status>;
  return <Dashboard />;
}

function Dashboard() {
  const [data, setData] = useState<Overview | null>(null);
  const [error, setError] = useState<ApiError | null>(null);
  const load = useCallback(() => api<Overview>("/v1/admin/overview").then(next => { setData(next); setError(null); }, setError), []);
  useEffect(() => { void load(); }, [load]);
  return <div className="page">
    <PageTitle page="Administration">Administration</PageTitle>
    <Problem error={error}><button type="button" onClick={() => void load()}>Try again</button></Problem>
    {!data && !error && <Bones kind="lines" />}
    {data && <>
      <p>{rupees(data.paid_minor)} in paid bookings. {data.refunds_pending} {data.refunds_pending === 1 ? "refund" : "refunds"} in progress.</p>
      {data.reviews.length > 0 && <div className="problem"><h2>Payments to review</h2><p>The payment result is unknown. The system keeps checking these.</p>
        <ul>{data.reviews.map(r => <li key={r.booking_id}>{rupees(r.amount_minor)}, booking {r.booking_id}, since {day(r.created_at)}</li>)}</ul></div>}
      <h2>Upcoming trains</h2>
      <div className="scroll" tabIndex={0} role="region" aria-label="Upcoming trains"><table>
        <thead><tr><th scope="col">Train</th><th scope="col">Date</th><th scope="col" className="number">Seats</th><th scope="col" className="number">Confirmed</th><th scope="col" className="number">Held</th><th scope="col" className="number">Waiting</th></tr></thead>
        <tbody>{data.trains.map(t => <tr key={t.run_id}><th scope="row">{t.service_name ?? t.service_code} <small>{t.service_code}</small></th><td>{day(`${t.origin_date}T12:00:00+05:30`)}</td>
          <td className="number">{t.seats}</td><td className="number">{t.confirmed}</td><td className="number">{t.held}</td><td className="number">{t.waiting}</td></tr>)}</tbody>
      </table></div>
      <p className="hint">Confirmed, held and waiting count passengers. One seat can serve several passengers on different parts of a route.</p></>}
    <NewTrain onSaved={load} />
    <Fares />
    <Tatkal />
  </div>;
}

function NewTrain({ onSaved }: { onSaved: () => Promise<void> }) {
  const [stops, setStops] = useState([0, 1]);
  const [coaches, setCoaches] = useState([0]);
  const [room, setRoom] = useState(false);
  const [saved, setSaved] = useState("");
  const [version, setVersion] = useState(0);
  const { busy, error, run } = useAction();
  return <section><h2>Publish a train</h2>
    <p>Check every detail first. Stops and seats cannot be changed after publishing.</p>
    <form key={version} onSubmit={event => {
      event.preventDefault();
      const form = new FormData(event.currentTarget);
      const text = (name: string) => String(form.get(name)).trim();
      setSaved("");
      void run(async () => {
        await api("/v1/admin/trains", { method: "POST", body: {
          service_code: text("code").toUpperCase(), service_name: text("name"), origin_date: text("departs0").slice(0, 10),
          stops: stops.map(i => ({ station_code: text(`station${i}`).toUpperCase(), station_name: text(`place${i}`), departure_at: `${text(`departs${i}`)}:00+05:30`, distance_km: Number(text(`km${i}`)) })),
          coaches: coaches.map(i => ({ class: text(`class${i}`), seats: Number(text(`seats${i}`)), tatkal_seats: Number(text(`tatkal${i}`)) })),
          waiting_room: room ? { grants_per_second: Number(text("rate")), capacity: Number(text("capacity")), opens_at: `${text("opens")}:00+05:30` } : null,
        } });
        setSaved(`${text("name")} is published.`);
        setStops([0, 1]); setCoaches([0]); setRoom(false); setVersion(v => v + 1);
        await onSaved();
      });
    }}>
      <div className="fields"><label>Train number<input name="code" required pattern="[A-Za-z0-9]{2,12}" title="2 to 12 letters or digits" /></label>
        <label>Train name<input name="name" required maxLength={80} /></label></div>
      {stops.map((id, i) => <fieldset key={id} className="fields"><legend>Stop {i + 1}</legend>
        <label>Station code<input name={`station${id}`} required pattern="[A-Za-z0-9]{2,8}" title="2 to 8 letters or digits" /></label>
        <label>Station name<input name={`place${id}`} required maxLength={80} /></label>
        <label>{i === stops.length - 1 ? "Arrives" : "Departs"} (India time)<input name={`departs${id}`} type="datetime-local" required min={`${isoDay(Date.now())}T00:00`} /></label>
        <label>Kilometres from first stop<input name={`km${id}`} type="number" required min={0} max={20000} defaultValue={i ? undefined : 0} /></label>
        {stops.length > 2 && <button type="button" onClick={() => setStops(stops.filter(s => s !== id))} aria-label={`Remove stop ${i + 1}`}>Remove</button>}
      </fieldset>)}
      <button type="button" onClick={() => setStops([...stops, Math.max(...stops) + 1])}>Add stop</button>
      {coaches.map((id, i) => <fieldset key={id} className="fields"><legend>Class {i + 1}</legend>
        <label>Class<select name={`class${id}`}>{Object.entries(classes).map(([code, name]) => <option key={code} value={code}>{name}</option>)}</select></label>
        <label>Seats<input name={`seats${id}`} type="number" required min={1} max={2000} /></label>
        <label>Of these, Tatkal<input name={`tatkal${id}`} type="number" required min={0} max={2000} defaultValue={0} /></label>
        {coaches.length > 1 && <button type="button" onClick={() => setCoaches(coaches.filter(c => c !== id))} aria-label={`Remove class ${i + 1}`}>Remove</button>}
      </fieldset>)}
      {coaches.length < 9 && <button type="button" onClick={() => setCoaches([...coaches, Math.max(...coaches) + 1])}>Add class</button>}
      <label className="check"><input type="checkbox" checked={room} onChange={e => setRoom(e.target.checked)} />Open sales through a waiting room</label>
      {room && <fieldset className="fields"><legend>Waiting room</legend>
        <label>Opens (India time)<input name="opens" type="datetime-local" required /></label>
        <label>Passengers let in each second<input name="rate" type="number" required min={1} max={1000} defaultValue={8} /></label>
        <label>Most people waiting<input name="capacity" type="number" required min={1} max={1000000} defaultValue={1000} /></label>
      </fieldset>}
      <Problem error={error} />
      <button className="primary" disabled={busy}>Publish train</button>
    </form>
    <p role="status">{saved}</p>
  </section>;
}

function Fares() {
  const [fares, setFares] = useState<Partial<Record<ClassCode, Fare>> | null>(null);
  const [code, setCode] = useState<ClassCode>("SL");
  const [saved, setSaved] = useState("");
  const { busy, error, run } = useAction();
  useEffect(() => { void run(async () => setFares(await api("/v1/admin/fares"))); }, [run]);
  const fare = fares?.[code];
  return <section><h2>Fares</h2>
    <p>The starting prices are samples. New prices apply to future holds only.</p>
    {fares && <form key={code} onSubmit={event => {
      event.preventDefault();
      const form = new FormData(event.currentTarget);
      const paise = (name: string) => Math.round(Number(form.get(name)) * 100);
      setSaved("");
      void run(async () => {
        const next = await api<Fare>(`/v1/admin/fares/${code}`, { method: "PUT", body: { base_minor: paise("base"), per_km_minor: paise("km"), tatkal_percent: Number(form.get("tatkal")) } });
        setFares({ ...fares, [code]: next });
        setSaved(`${classes[code]} fare saved.`);
      });
    }}>
      <div className="fields">
        <label>Class<select value={code} onChange={e => { setCode(e.target.value as ClassCode); setSaved(""); }}>{Object.entries(classes).map(([value, name]) => <option key={value} value={value}>{name}</option>)}</select></label>
        <label>Base fare (₹)<input name="base" type="number" step="0.01" min={0} max={100000} required defaultValue={fare && fare.base_minor / 100} /></label>
        <label>Per kilometre (₹)<input name="km" type="number" step="0.01" min={0} max={1000} required defaultValue={fare && fare.per_km_minor / 100} /></label>
        <label>Tatkal extra (%)<input name="tatkal" type="number" min={0} max={200} required defaultValue={fare?.tatkal_percent} /></label>
      </div>
      <button className="primary" disabled={busy}>Save fare</button>
    </form>}
    <Problem error={error} /><p role="status">{saved}</p>
  </section>;
}

function Tatkal() {
  const [saved, setSaved] = useState("");
  const { busy, error, run } = useAction();
  return <section><h2>Allow Tatkal booking</h2>
    <p>Check the passenger’s identity first. Only allowed accounts can book Tatkal seats.</p>
    <form onSubmit={event => {
      event.preventDefault();
      const form = new FormData(event.currentTarget);
      const email = String(form.get("email")), account_id = String(form.get("account")).trim();
      setSaved("");
      void run(async () => { await api("/v1/admin/tatkal-eligibility", { method: "POST", body: { email, account_id } }); setSaved(`${email} can now book Tatkal.`); });
    }}>
      <div className="fields"><label>Account email<input name="email" type="email" required /></label>
        <label>Account ID, shown in their My trips<input name="account" required pattern="[0-9a-fA-F\-]{36}" title="36 letters, digits and hyphens" /></label></div>
      <Problem error={error} /><button className="primary" disabled={busy}>Allow Tatkal</button>
    </form><p role="status">{saved}</p>
  </section>;
}
