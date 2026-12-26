import { useState, type FormEvent } from "react";
import { pending, session, submit, type Command, type Traveller } from "./api";
import { isoDay, classes, day, people, quotas, rupees, time } from "./format";
import { UnconfirmedEmail } from "./account";
import { Status } from "./pages";
import { choice } from "./search";
import { Coach } from "./scene";
import { ProgressButton } from "./ui/progress";
import { go, Link, PageTitle, Problem, useAction, useSite } from "./state";

export function TravellerFields({ count, initial, busy }: { count: number; initial?: Traveller[]; busy: boolean }) {
  return <>{Array.from({ length: count }, (_, i) => <fieldset key={i} className="traveller" disabled={busy}>
    <legend>Passenger {i + 1}</legend>
    <label>Full name<input name={`name${i}`} required minLength={2} maxLength={80} autoComplete={i ? "off" : "name"} defaultValue={initial?.[i]?.name} /></label>
    <label>Age<input name={`age${i}`} type="number" inputMode="numeric" required min={0} max={120} defaultValue={initial?.[i]?.age} /></label>
  </fieldset>)}</>;
}
export function readTravellers(form: HTMLFormElement, count: number): Traveller[] {
  const data = new FormData(form);
  return Array.from({ length: count }, (_, i) => ({ name: String(data.get(`name${i}`)), age: Number(data.get(`age${i}`)) }));
}

export function owner(email: string | null | undefined) { return email ?? session.token; }

export function Book() {
  const { profile, stations, config } = useSite();
  const [selected] = useState(choice.get);
  const [note, setNote] = useState("");
  const { busy, error, run } = useAction();
  if (!selected) return <Status art="seat" page="Book" title="Choose a train first"><p>Pick a train and class, and we will bring you back here.</p>
    <button type="button" className="primary" onClick={() => go("/search")}>Find a train</button></Status>;

  const { journey, passengers } = selected;
  const station = (code: string) => stations.find(s => s.code === code)?.name ?? code;
  const wait = selected.seats.waitlist_required || selected.seats.available_seats < passengers;
  const minutes = Math.round((config?.hold_seconds ?? 300) / 60);
  // The request being sent right now is not an earlier one.
  const held = !busy && pending.get();
  const back = `/search?${new URLSearchParams({ from: selected.from, to: selected.to, date: isoDay(journey.departure_at!), class: selected.class, quota: selected.quota, passengers: String(passengers) })}`;

  const send = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const travellers = wait ? [] : readTravellers(event.currentTarget, passengers);
    void run(async () => {
      const command: Command = {
        key: crypto.randomUUID(), owner: owner(profile?.email), gated: journey.gated, wait, travellers,
        label: `${station(selected.from)} to ${station(selected.to)}`,
        body: { run_id: journey.run_id, from_stop: journey.from_stop, to_stop: journey.to_stop, passengers, class: selected.class, quota: selected.quota },
      };
      setNote(wait ? "Joining the waitlist" : "Holding your seats");
      try {
        const result = await submit(command, setNote);
        go(result.kind === "booking" ? `/trip/${result.id}` : "/trips", true);
      } catch (cause) {
        if (pending.get()) go("/recover", true);
        throw cause;
      }
    });
  };

  return <div className="page split">
    <Link href={back} className="back">Back to trains</Link>
    <PageTitle page="Book">{wait ? "Join the waitlist" : "Who is travelling?"}</PageTitle>
    <div>
      {held ? <div className="problem"><p>An earlier request is unfinished. Check it before starting another.</p>
        <button type="button" onClick={() => go("/recover")}>Check earlier request</button></div>
      : !profile ? <div className="gate panel"><p>Sign in so your seats and ticket stay with you.</p>
        <button type="button" className="primary" onClick={() => go("/sign-in?next=/book")}>Sign in or create an account</button></div>
      : config?.email && profile.email && !profile.email_confirmed ? <UnconfirmedEmail />
      : <form onSubmit={send}>
        {wait ? <p>We will offer you {passengers === 1 ? "a seat" : "seats"} in turn as they come free.
            {passengers > 1 && " A group may get its seats in more than one offer."} Each offer lasts {minutes} minutes and appears in My trips. {config?.email && profile.email ? "We will email you each time." : "We cannot message you, so keep checking."}</p>
          : <><p>Enter each name as it appears on the ID they will carry.</p>
            <TravellerFields count={passengers} busy={busy} /></>}
        <p role="status" className="visually-hidden">{busy && note}</p>
        <Problem error={error} />
        <ProgressButton busy={busy} note={note}>{wait ? "Join waitlist" : `Hold ${passengers === 1 ? "seat" : `${passengers} seats`} for ${minutes} minutes`}</ProgressButton>
      </form>}
    </div>
    <aside className="summary" aria-label="Your journey">
      <h2>{journey.service_name ?? journey.service_code}</h2>
      <ol className="stops">
        <li><b>{time(journey.departure_at!)}</b><span>{station(selected.from)}<small>{day(journey.departure_at!)}</small></span></li>
        <li><b>{time(journey.destination_at!)}</b><span>{station(selected.to)}<small>{day(journey.destination_at!)}</small></span></li>
      </ol>
      <dl>
        <div><dt>Class</dt><dd>{classes[selected.class]}, {quotas[selected.quota]}</dd></div>
        <div><dt>Travelling</dt><dd>{people(passengers)}</dd></div>
        <div className="total"><dt>Total fare</dt><dd>{rupees(journey.fares[selected.class]![selected.quota] * passengers)}</dd></div>
      </dl>
    </aside>
    <Coach kind={selected.class} seats={[]} />
  </div>;
}

/** Reached after a lost answer. The saved key makes sending again safe. */
export function Recover() {
  const { profile } = useSite();
  const [command] = useState(pending.get);
  const [note, setNote] = useState("");
  const { busy, error, run } = useAction();
  if (!command) return <Status art="clear" page="Check request" title="Nothing is waiting">
    <p>Your requests are all finished.</p><button type="button" className="primary" onClick={() => go("/trips")}>View my trips</button></Status>;
  return <div className="page narrow">
    <PageTitle page="Check request">We did not get an answer</PageTitle>
    {/* Signing in as someone else clears the request, so a signed-in viewer owns it. */}
    {profile ? <p>Your request for {command.label} may already have gone through.</p>
      : <p>A request sent from this tab may already have gone through.</p>}
    {!profile ? <><p>Sign in to the same account to check it.</p>
        <button type="button" className="primary" onClick={() => go("/sign-in?next=/recover")}>Sign in</button></>
      : <><p>Checking uses the same request number, so you will not be booked twice.</p>
        <p role="status" className="visually-hidden">{busy && note}</p>
        <Problem error={error} />
        <div className="actions">
          <ProgressButton type="button" busy={busy} note={note} onClick={() => void run(async () => {
            setNote("Checking your request");
            const result = await submit(command, setNote);
            go(result.kind === "booking" ? `/trip/${result.id}` : "/trips", true);
          })}>Check request</ProgressButton>
          <button type="button" disabled={busy} onClick={() => go("/trips")}>View my trips</button>
        </div></>}
  </div>;
}
