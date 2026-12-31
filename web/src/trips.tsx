import { useCallback, useEffect, useRef, useState } from "react";
import { api, ApiError, change, openPayment, pending, saveTravellers, type Booking, type TripBooking, type Trips } from "./api";
import { ChangePassword, UnconfirmedEmail } from "./account";
import { readTravellers, TravellerFields } from "./book";
import { Coach } from "./scene";
import { Art, Bones, Status } from "./pages";
import { Handoff } from "./ui/handoff";
import { berth, inCoach, position, classes, day, people, quotas, rupees, status, time } from "./format";
import { go, Link, PageTitle, Problem, useAction, useSite } from "./state";
import { CardForm } from "./stripe";
import { Copy } from "./ui/copy";
import { HoldButton } from "./ui/hold";
import { ProgressButton } from "./ui/progress";
import { usePull } from "./ui/pull";
import { tilt } from "./ui/tilt";
import { UnrollSearch } from "./ui/unroll";

const settling = (trip: Pick<TripBooking, "state" | "payment">) =>
  trip.payment === "PENDING" || trip.payment === "REFUND_PENDING";

/** Answers can arrive out of order. `shows` is false for one that was asked before the answer already on screen. */
function useOrder() {
  const asked = useRef(0), shown = useRef(0);
  return useCallback(() => {
    const turn = ++asked.current;
    return { shows: () => turn >= shown.current && (shown.current = turn, true) };
  }, []);
}

export function TripList() {
  const { profile, stations, expire } = useSite();
  const [data, setData] = useState<Trips | null>(null);
  const [error, setError] = useState<ApiError | null>(null);
  const [wish, setWish] = useState("");
  const action = useAction();
  const [leaving, setLeaving] = useState<string | null>(null);
  const [older, setOlder] = useState<Pick<Trips, "bookings" | "next_before"> | null>(null);
  const order = useOrder();
  const load = useCallback(() => {
    const answer = order();
    return api<Trips>("/v1/me/trips").then(next => { if (answer.shows()) { setData(next); setError(null); } }, (cause: ApiError) => {
      if (cause.status === 401) expire();
      if (answer.shows()) setError(cause);
    });
  }, [expire, order]);
  useEffect(() => { if (profile) void load(); }, [profile, load]);
  const active = data && (data.waiting.some(w => !w.ended) || data.bookings.some(b => b.state === "HELD" || settling(b)));
  useEffect(() => {
    if (!active) return;
    const timer = setInterval(() => { if (!document.hidden) void load(); }, 5000);
    return () => clearInterval(timer);
  }, [active, load]);
  const pull = usePull<HTMLDivElement>(load);
  const [turning, setTurning] = useState(0);
  if (!profile) return <SignInFirst next="/trips" />;
  const station = (code: string | null) => stations.find(s => s.code === code)?.name ?? code ?? "Unknown station";
  // New bookings push trips from the first page onto the next, so show each once.
  const bookings = [...new Map([...(older?.bookings ?? []), ...(data?.bookings ?? [])].map(b => [b.id, b])).values()];
  bookings.sort((a, b) => b.created_at.localeCompare(a.created_at));
  const wanted = wish.toLowerCase().replace(/\s+/g, " ").trim(), digits = wanted.replace(/\s/g, "");
  const matches = (origin: string | null, destination: string | null, ...more: (string | null | undefined)[]) => !wanted
    || [origin, destination, station(origin), station(destination), ...more].some(text => text?.toLowerCase().includes(wanted) || (/^\d+$/.test(digits) && text?.includes(digits)));
  const shownWaiting = (data?.waiting ?? []).filter(w => matches(w.origin, w.destination, w.service_name, w.service_code));
  const shownBookings = bookings.filter(b => matches(b.origin, b.destination, b.service_name, b.service_code, b.pnr));
  const next = older ? older.next_before : data?.next_before;
  return <div className="page pulls" ref={pull}>
    <div className="pull-sign" aria-hidden="true"><i /><span className="more">Pull to refresh</span><span className="ready">Let go to refresh</span><span className="busy">Checking your trips</span></div>
    <div className="title-row"><PageTitle page="My trips">My trips</PageTitle>
      <div className="tools">{bookings.length + (data?.waiting.length ?? 0) > 1 && <UnrollSearch label="Search these trips" value={wish} onChange={setWish} />}
        {/* The same thing for a mouse, a keyboard and a screen reader. */}
        {data && <button type="button" className="round" aria-label="Refresh trips" onClick={() => { setTurning(n => n + 1); void load(); }}>
          <svg viewBox="0 0 24 24" aria-hidden="true" style={{ rotate: `${turning * 360}deg` }}><path d="M19.5 12a7.5 7.5 0 1 1-2.2-5.3M19.5 3.5v4.2h-4.2" /></svg></button>}</div></div>
    <p role="status" className="visually-hidden">{wanted && data && `${shownWaiting.length + shownBookings.length} ${shownWaiting.length + shownBookings.length === 1 ? "trip" : "trips"} found`}</p>
    {pending.get() && <div className="problem"><p>One request did not get an answer.</p><button type="button" onClick={() => go("/recover")}>Check request</button></div>}
    <Problem error={error}><button type="button" onClick={() => void load()}>Try again</button></Problem>
    <Problem error={action.error} />
    {(data || !error) && <Handoff kind="trips" ready={data !== null}>
    {data && !data.waiting.length && !data.bookings.length && <div className="empty"><Art kind="seat" /><p>You have no trips yet.</p>
      <button type="button" className="primary" onClick={() => go("/search")}>Find a train</button></div>}
    {data && wanted && !shownWaiting.length && !shownBookings.length && <p className="empty">No trip here matches “{wish.trim()}”.{next && " It may be among your older trips."}</p>}
    {shownWaiting.length > 0 && <><h2>Waitlist</h2><ul className="trips">{shownWaiting.map(entry => <li key={entry.id} className={entry.ended ? "stop" : "wait"}>
      <div><h3>{station(entry.origin)} to {station(entry.destination)}</h3>
        <p>{entry.service_name ?? entry.service_code}, {day(`${entry.origin_date}T12:00:00+05:30`)}</p>
        <p>{people(entry.passengers)}, {classes[entry.class]}</p></div>
      {entry.ended ? <p className="tag">No seat came free</p> : <p className="tag wait">Waiting with ticket {entry.ticket}</p>}
      {entry.ended ? <p>The passenger list is final and this request has ended. You were not charged.</p> : leaving === entry.id
        ? <div className="actions"><HoldButton action="Give up my place" disabled={action.busy} onDone={() => void action.run(async () => {
            await api(`/v1/waitlist/${entry.id}/cancel`, { method: "POST" });
            setLeaving(null);
            await load();
          })} /><button type="button" autoFocus onClick={() => setLeaving(null)}>Keep waiting</button></div>
        : <button type="button" onClick={() => setLeaving(entry.id)} aria-label={`Leave waitlist for ${station(entry.origin)} to ${station(entry.destination)}`}>Leave waitlist</button>}
    </li>)}</ul></>}
    {profile.email && <p className="hint order-last">Your account ID is {profile.account_id}. Staff may ask for it when they check your identity.</p>}
    {shownBookings.length > 0 && <><h2>Bookings</h2><ul className="trips">{shownBookings.map(trip => {
      const now = status(trip);
      return <li key={trip.id} className={now.tone}>
        <div><h3><Link href={`/trip/${trip.id}`}>{station(trip.origin)} to {station(trip.destination)}</Link></h3>
          <p>{trip.service_name ?? trip.service_code}, {trip.departure_at ? `${day(trip.departure_at)} at ${time(trip.departure_at)}` : day(`${trip.origin_date}T12:00:00+05:30`)}</p>
          <p>{people(trip.passengers)}, {classes[trip.class]}{trip.pnr && `, PNR ${trip.pnr}`}</p></div>
        <p className={`tag ${now.tone}`}>{now.text}</p>
      </li>;
    })}</ul></>}
    {data && next && <button type="button" disabled={action.busy} onClick={() => void action.run(async () => {
      const page = await api<Trips>(`/v1/me/trips?before=${next}`);
      setOlder({ bookings: [...(older ?? data).bookings, ...page.bookings], next_before: page.next_before });
    })}>Show older trips</button>}
    </Handoff>}
    <UnconfirmedEmail />
    {profile.email && <ChangePassword />}
  </div>;
}

export function SignInFirst({ next }: { next: string }) {
  return <Status art="seat" page="Sign in" title="Sign in to continue">
    <p>Your trips are linked to your account.</p>
    <button type="button" className="primary" onClick={() => go(`/sign-in?next=${encodeURIComponent(next)}`)}>Sign in or create an account</button></Status>;
}

export function Trip({ id }: { id: string }) {
  const { profile, stations, expire, config } = useSite();
  const stripeKey = config?.stripe_key ?? null;
  const [secret, setSecret] = useState<string | null>(null);
  const [approved, setApproved] = useState(false);
  const [view, setView] = useState<{ booking: Booking; trip: TripBooking | undefined; skew: number } | null>(null);
  const [error, setError] = useState<ApiError | null>(null);
  const [confirming, setConfirming] = useState(false);
  const [editing, setEditing] = useState(false);
  const action = useAction();
  const cancelButton = useRef<HTMLButtonElement>(null);
  const order = useOrder();
  const load = useCallback(async () => {
    const answer = order();
    try {
      // Sequential, so the payment shown is never older than the booking.
      const booking = await api<Booking>(`/v1/bookings/${id}`);
      const trips = await api<Trips>(`/v1/me/trips?booking=${id}`);
      if (!answer.shows()) return;
      setView({ booking, trip: trips.bookings[0], skew: Date.parse(trips.as_of) - Date.now() });
      setError(null);
    } catch (cause) {
      const failure = cause as ApiError;
      if (failure.status === 401) expire();
      if (answer.shows()) setError(failure);
    }
  }, [id, expire, order]);
  useEffect(() => { if (profile) void load(); }, [profile, load]);
  // With Stripe, an opened payment waits for the customer until they approve the card.
  const unapproved = stripeKey !== null && !approved && view?.booking.state === "HELD" && view.trip?.payment === "PENDING";
  // The booking can change between the two reads. Read again until they agree.
  const waiting = !unapproved && view?.trip && (settling(view.trip) || view.trip.state !== view.booking.state
    || (view.trip.state === "HELD" && view.trip.payment !== null));
  useEffect(() => {
    if (!waiting) return;
    const timer = setInterval(() => void load(), 1200);
    return () => clearInterval(timer);
  }, [waiting, load]);

  if (!profile) return <SignInFirst next={`/trip/${id}`} />;
  if (!view && error?.status === 404) return <Status art="ticket" page="Trip" title="Trip not found"><p>This booking does not exist, or it belongs to another account.</p>
    <button type="button" className="primary" onClick={() => go("/trips")}>View my trips</button></Status>;
  if (!view) return <div className="page split trip"><PageTitle page="Trip">Your trip</PageTitle>
    <div><Problem error={error}><button type="button" onClick={() => void load()}>Try again</button></Problem>{!error && <Bones kind="ticket" />}</div></div>;

  const { booking, trip } = view;
  const station = (code: string | null | undefined) => stations.find(s => s.code === code)?.name ?? code ?? "Unknown station";
  const now = status(trip ?? { state: booking.state, payment: null });
  const payable = booking.state === "HELD" && (!trip?.payment || unapproved);
  const named = booking.travellers.length === booking.passengers;
  const total = trip?.amount_minor ?? booking.fare_minor ?? booking.passengers * 10000;
  const act = (kind: "checkout" | "cancel") => void action.run(async () => {
    try { await change(id, kind, trip?.refund_minor); } finally { setConfirming(false); await load(); }
  });
  const openCard = async () => {
    const { client_secret } = await openPayment(id);
    setSecret(client_secret ?? null);
    // Nothing left to approve, so the server is already finishing this payment.
    if (!client_secret) setApproved(true);
    await load();
  };
  const heading = booking.state === "CONFIRMED" ? "You are booked" : payable ? (named ? "Pay to confirm your seats" : "Add passenger details") : now.text;

  const seated = (booking.state === "HELD" || booking.state === "CONFIRMED") && booking.seat_numbers.length > 0;
  return <div className={seated ? "page split trip" : "page narrow"}>
    <Link href="/trips" className="back">Back to my trips</Link>
    <PageTitle page={heading}>{heading}{booking.state === "CONFIRMED" && <svg className="booked" viewBox="0 0 40 40" aria-hidden="true"><circle pathLength="1" cx="20" cy="20" r="17" /><path pathLength="1" d="m12 20.5 5.5 5.5L28.5 15" /></svg>}</PageTitle>
    <div>
    <div role="status">{waiting && <p className="progress">{booking.state === "HELD" ? "Confirming your payment. This usually takes a few seconds." : "Your refund is being processed."}</p>}</div>
    {payable && <Countdown until={Date.parse(booking.expires_at) - view.skew} onEnd={load} />}
    <Problem error={error}><button type="button" onClick={() => void load()}>Try again</button></Problem>
    <Problem error={action.error} />

    <article className={`ticket ${now.tone}`} aria-label="Ticket" {...tilt}>
      <header>
        <div><h2>{trip?.service_name ?? trip?.service_code ?? "Train"}</h2>{trip && <p>{trip.service_code}</p>}</div>
        {booking.pnr ? <p className="pnr"><span>PNR</span><b>{booking.pnr.replace(/(\d{3})(\d{3})(\d{4})/, "$1 $2 $3")}</b><Copy text={booking.pnr} name="Copy PNR" /></p> : <p className={`tag ${now.tone}`}>{now.text}</p>}
      </header>
      {trip && <ol className="stops">
        <li><b>{trip.departure_at ? time(trip.departure_at) : ""}</b><span>{station(trip.origin)}{trip.departure_at && <small>{day(trip.departure_at)}</small>}</span></li>
        <li><b>{trip.destination_at ? time(trip.destination_at) : ""}</b><span>{station(trip.destination)}{trip.destination_at && <small>{day(trip.destination_at)}</small>}</span></li>
      </ol>}
      {named && !editing && <table><caption className="visually-hidden">Passengers</caption>
        <thead><tr><th scope="col">Passenger</th><th scope="col">Age</th><th scope="col">{booking.shared_berth ? "Shared place" : "Seat"}</th></tr></thead>
        <tbody>{booking.travellers.map((person, i) => <tr key={i}><td>{person.name}</td><td>{person.age}</td><td><b>{berth(booking.seat_numbers[i]!)}</b>{position(booking.seat_numbers[i]!) && <small> {position(booking.seat_numbers[i]!)}</small>}</td></tr>)}</tbody></table>}
      <dl>
        <div><dt>Class</dt><dd>{classes[booking.class]}, {quotas[booking.quota]}</dd></div>
        {!named && <div><dt>Seats</dt><dd>{booking.seat_numbers.map(berth).join(", ")}</dd></div>}
        <div className="total"><dt>Total fare</dt><dd>{rupees(total)}</dd></div>
        {booking.state === "CANCELLED" && trip?.refund_minor != null && <div><dt>Refund</dt><dd>{rupees(trip.refund_minor)}</dd></div>}
      </dl>
      {booking.state === "CONFIRMED" && trip?.charted && <p><b>Chart prepared.</b> The passenger list is final.</p>}
      {/* Real train names make this look genuine, so it must say so on paper too. */}
      <p className="test-ticket">Test ticket. Not valid for travel, and not issued by Indian Railways.</p>
    </article>

    {payable && (!named || editing) && <form onSubmit={event => {
      event.preventDefault();
      const travellers = readTravellers(event.currentTarget, booking.passengers);
      void action.run(async () => { await saveTravellers(id, travellers); setEditing(false); await load(); });
    }}>
      <TravellerFields count={booking.passengers} initial={booking.travellers} busy={action.busy} />
      <button className="primary" disabled={action.busy}>Save passengers</button>
    </form>}
    {payable && named && !editing && <>
      {!stripeKey && <p className="notice">Payments are simulated. No card is needed and no money moves.</p>}
      {stripeKey?.startsWith("pk_test_") && <p className="notice">Stripe test mode. Use a Stripe test card. No money moves.</p>}
      {stripeKey && secret && <CardForm publishableKey={stripeKey} secret={secret} amount={total} onApproved={openCard} />}
      <div className="actions">
        {!(stripeKey && secret) && <ProgressButton type="button" busy={action.busy} note={stripeKey ? "Opening the card form" : "Paying"}
          onClick={() => stripeKey ? void action.run(openCard) : act("checkout")}>{stripeKey ? "Continue to payment" : `Pay ${rupees(total)}`}</ProgressButton>}
        {!trip?.payment && <button type="button" disabled={action.busy} onClick={() => setEditing(true)}>Edit passengers</button>}
      </div></>}
    {booking.state === "CONFIRMED" && <button type="button" className="no-print" onClick={() => print()}>Print ticket</button>}
    {(payable || booking.state === "CONFIRMED") && (confirming
      ? <div className="problem"><p>{payable ? "Your seats will be released to other passengers." : refund(trip)}</p>
        <div className="actions"><HoldButton action={payable ? "Release seats" : "Cancel trip"} disabled={action.busy} onDone={() => act("cancel")} />
          <button type="button" autoFocus disabled={action.busy} onClick={() => { setConfirming(false); setTimeout(() => cancelButton.current?.focus()); }}>Keep trip</button></div></div>
      : <p className="no-print"><button type="button" ref={cancelButton} className="quiet" onClick={() => void load().then(() => setConfirming(true))}>{payable ? "Release these seats" : "Cancel this trip"}</button></p>)}
    {!payable && booking.state !== "CONFIRMED" && !waiting && <button type="button" className="primary" onClick={() => go("/search")}>Find another train</button>}
    </div>
    {seated && booking.seat_numbers.every(inCoach) && <Coach kind={booking.class} seats={booking.seat_numbers} names={named ? booking.travellers.map(t => t.name) : undefined} />}
  </div>;
}

/** Says what comes back before the passenger decides. */
function refund(trip: TripBooking | undefined): string {
  const back = trip?.refund_minor, paid = trip?.amount_minor;
  const undo = "Your seats will be released, and you cannot undo this.";
  if (back == null || paid == null) return undo;
  return back === 0 ? `No refund is due this close to departure, or for this kind of ticket. ${undo}`
    : back === paid ? `You will get ${rupees(back)} back. ${undo}`
    : `You will get ${rupees(back)} of ${rupees(paid)} back. ${undo}`;
}

function Countdown({ until, onEnd }: { until: number; onEnd: () => Promise<void> }) {
  const [left, setLeft] = useState(() => until - Date.now());
  const finished = useRef(false);
  useEffect(() => {
    finished.current = false;
    const tick = () => {
      const next = until - Date.now();
      setLeft(next);
      // Ask the server once the hold is over. It decides, not this clock.
      if (next <= -1500 && !finished.current) { finished.current = true; void onEnd(); }
    };
    tick();
    const timer = setInterval(tick, 1000);
    return () => clearInterval(timer);
  }, [until, onEnd]);
  const seconds = Math.max(0, Math.ceil(left / 1000));
  return <p className="countdown" role="timer">{seconds ? <>Held for <b>{Math.floor(seconds / 60)}:{String(seconds % 60).padStart(2, "0")}</b></> : "This hold has ended."}</p>;
}
