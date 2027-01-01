export type ClassCode = "SL" | "2S" | "FC" | "3E" | "3A" | "2A" | "CC" | "EC" | "1A";
export type Quota = "GENERAL" | "TATKAL";
export interface Profile { account_id: string; name: string; email: string | null; email_confirmed: boolean; is_admin: boolean }
export interface Station { code: string; name: string; state: string | null; latitude: number | null; longitude: number | null; trains: number }
export interface Config { demo: boolean; payments: "simulated" | "stripe"; stripe_key: string | null; hold_seconds: number; email: boolean; assistant: boolean }
export interface Journey {
  run_id: string; from_stop: number; to_stop: number; service_code: string; service_name: string | null;
  origin_date: string; departure_at: string | null; destination_at: string | null; gated: boolean;
  tatkal_opens: Partial<Record<ClassCode, string>>; distance_km: number | null;
  fares: Partial<Record<ClassCode, Record<Quota, number>>>;
}
export interface Availability { available_seats: number; waitlist_required: boolean }
export interface Traveller { name: string; age: number }
export interface HoldBody {
  run_id: string; from_stop: number; to_stop: number; passengers: number; class: ClassCode; quota: Quota;
}
export interface Booking {
  id: string; state: "HELD" | "CONFIRMED" | "CANCELLED" | "EXPIRED"; passengers: number; class: ClassCode;
  quota: Quota; expires_at: string; seat_numbers: number[]; shared_berth: boolean; fare_minor: number | null;
  pnr: string | null; travellers: Traveller[];
}
export interface TripBooking {
  id: string; created_at: string; state: Booking["state"]; passengers: number; class: ClassCode; quota: Quota;
  service_code: string; service_name: string | null; origin_date: string; origin: string | null;
  destination: string | null; departure_at: string | null; destination_at: string | null; expires_at: string;
  payment: "PENDING" | "PAID" | "FAILED" | "REVIEW_REQUIRED" | "REFUND_PENDING" | "REFUNDED" | null;
  amount_minor: number | null; refund_minor: number | null; charted: boolean; fare_minor: number | null; pnr: string | null; seat_numbers: number[]; shared_berth: boolean;
}
export interface TripWaiter {
  id: string; ticket: number; ended: boolean; passengers: number; class: ClassCode; quota: Quota; service_code: string;
  service_name: string | null; origin_date: string; origin: string | null; destination: string | null;
}
export interface Trips { bookings: TripBooking[]; waiting: TripWaiter[]; next_before: string | null; as_of: string }

export class ApiError extends Error {
  constructor(message: string, readonly status: number, readonly code?: string) { super(message); }
  /** The server may have acted even though no usable answer arrived. */
  get uncertain() { return this.status === 0 || this.status >= 500; }
}

// The token lives only in this tab. It is never placed in a URL or shared storage.
const TOKEN = "session";
export const session = {
  get token() { return sessionStorage.getItem(TOKEN); },
  set token(value: string | null) {
    if (value) sessionStorage.setItem(TOKEN, value);
    else sessionStorage.removeItem(TOKEN);
  },
};

interface Options { method?: string; body?: unknown; headers?: Record<string, string>; timeout?: number; token?: string | null; cache?: RequestCache }

async function send(path: string, { method = "GET", body, headers, timeout = 9000, token = session.token, cache = "no-store" }: Options = {}) {
  let response: Response;
  try {
    response = await fetch(path, {
      method, cache, signal: AbortSignal.timeout(timeout),
      headers: {
        ...(token && { Authorization: `Bearer ${token}` }),
        ...(body !== undefined && { "Content-Type": "application/json" }), ...headers,
      },
      body: body === undefined ? undefined : JSON.stringify(body),
    });
  } catch {
    throw new ApiError("The connection dropped. Check your network, then try again.", 0);
  }
  if (response.ok) return response;
  const detail = await response.json().catch(() => ({})) as { message?: string; code?: string };
  const fallback = response.status === 429 ? "Many people are booking right now. Wait a moment, then try again."
    : response.status >= 500 ? "The booking service is not responding. Try again in a moment."
    : "That request was not accepted. Check the details and try again.";
  throw new ApiError(detail.message ? `${detail.message}.`.replace("..", ".") : fallback, response.status, detail.code);
}

export async function api<T>(path: string, options?: Options): Promise<T> {
  const response = await send(path, options);
  try {
    // Only these answers have no content. An empty one elsewhere was cut short.
    return ([202, 204].includes(response.status) ? undefined : await response.json()) as T;
  } catch {
    throw new ApiError("The connection dropped. Check your network, then try again.", 0);
  }
}

/** Seat counts are safe to ask for again, so ride out brief load shedding. */
export async function availability(run: Journey, travelClass: ClassCode, quota: Quota): Promise<Availability> {
  const query = new URLSearchParams({
    from_stop: String(run.from_stop), to_stop: String(run.to_stop), class: travelClass, quota,
  });
  for (let attempt = 0; ; attempt++) {
    try {
      return await api(`/v1/runs/${run.run_id}/availability?${query}`);
    } catch (error) {
      if (!(error instanceof ApiError) || error.status !== 429 || attempt === 3) throw error;
      await new Promise(resolve => setTimeout(resolve, 200 * 2 ** attempt * (0.5 + Math.random())));
    }
  }
}

/** Run at most three at once. The server allows few seat counts in parallel. */
export async function inTurn<T, R>(items: T[], work: (item: T) => Promise<R>, report?: (done: number) => void): Promise<R[]> {
  const results: R[] = [];
  let next = 0, done = 0;
  const worker = async () => {
    while (next < items.length) {
      const index = next++;
      results[index] = await work(items[index]!);
      report?.(++done / items.length);
    }
  };
  await Promise.all([worker(), worker(), worker()]);
  return results;
}

/**
 * A command is stored before it is sent, with one key that never changes. After a
 * lost answer, sending the same command again returns the original booking.
 */
export interface Command {
  key: string; owner: string | null; gated: boolean; wait: boolean; body: HoldBody; travellers: Traveller[]; label: string;
}
const PENDING = "pending";
export const pending = {
  get(): Command | null { return JSON.parse(sessionStorage.getItem(PENDING) ?? "null") as Command | null; },
  set(command: Command) { sessionStorage.setItem(PENDING, JSON.stringify(command)); },
  clear() { sessionStorage.removeItem(PENDING); },
};

interface QueueState { state: string; ticket: number; grant?: string; opens_at: string | null }

async function admission(command: Command, token: string | null, onWait: (text: string) => void): Promise<Record<string, string>> {
  const path = `/v1/runs/${command.body.run_id}/queue`;
  const scope = new URLSearchParams({ class: command.body.class, quota: command.body.quota });
  let queue = await api<QueueState>(`${path}?${scope}`, { method: "POST", token });
  while (queue.state === "WAITING") {
    onWait(`You are in the waiting room with ticket ${queue.ticket}. Keep this page open.`);
    const response = await send(`${path}/events`, { timeout: 40000, token });
    const reader = response.body!.pipeThrough(new TextDecoderStream()).getReader();
    let buffer = "";
    try {
      while (queue.state === "WAITING") {
        const { done, value } = await reader.read();
        if (done) break;
        buffer += value;
        const lines = buffer.split("\n");
        buffer = lines.pop() ?? "";
        for (const line of lines) if (line.startsWith("data:")) queue = JSON.parse(line.slice(5)) as QueueState;
      }
    } catch {
      // The place in the queue is stored by the server, so reconnect to it.
      await new Promise(resolve => setTimeout(resolve, 1000));
      sameSession(token);
      queue = await api<QueueState>(path, { token });
    } finally {
      await reader.cancel().catch(() => undefined);
    }
  }
  if (queue.state === "USED") return {};
  if (queue.state === "EXPIRED") throw new ApiError("Your turn passed before the seats were held. Try again to rejoin the waiting room.", 409);
  if (!queue.grant) throw new ApiError("Booking for this train has closed.", 409);
  return { "X-Admission-Grant": queue.grant };
}

/** Waiting can outlast a sign-out. Never continue under whoever signs in next. */
function sameSession(token: string | null) {
  if (session.token !== token) throw new ApiError("You signed out, so this request stopped.", 401);
}

export type Outcome = { kind: "booking"; id: string } | { kind: "waiting"; ticket: number };

export async function submit(command: Command, onWait: (text: string) => void): Promise<Outcome> {
  const token = session.token;
  const finished = () => { if (pending.get()?.key === command.key) pending.clear(); };
  pending.set(command);
  try {
    const headers: Record<string, string> = { "Idempotency-Key": command.key };
    if (command.gated) Object.assign(headers, await admission(command, token, onWait));
    sameSession(token);
    if (command.wait) {
      const entry = await api<{ ticket: number }>("/v1/waitlist", { method: "POST", headers, body: command.body, token });
      finished();
      return { kind: "waiting", ticket: entry.ticket };
    }
    const booking = await api<Booking>("/v1/holds", { method: "POST", headers, body: command.body, token });
    finished();
    // The trip page asks again if saving names fails, so the hold is never lost.
    if (command.travellers.length && booking.state === "HELD") {
      await saveTravellers(booking.id, command.travellers, token).catch(() => undefined);
    }
    return { kind: "booking", id: booking.id };
  } catch (error) {
    const retryable = error instanceof ApiError &&
      (error.uncertain || error.status === 429 || error.status === 401 || error.code === "inventory_busy");
    if (!retryable) finished();
    throw error;
  }
}

export const saveTravellers = (id: string, travellers: Traveller[], token = session.token) =>
  api<Booking>(`/v1/bookings/${id}/travellers`, { method: "PUT", body: { travellers }, token });

/** Safe to repeat: the server resumes one payment per booking. */
export const openPayment = (id: string) =>
  api<{ client_secret?: string }>(`/v1/bookings/${id}/checkout`, { method: "POST" });

/** End a session on the server. Reports whether the server confirmed it. */
export async function revoke(token: string): Promise<boolean> {
  for (let attempt = 0; attempt < 4; attempt++) {
    try {
      await api("/v1/session", { method: "DELETE", token });
      return true;
    } catch (error) {
      if (error instanceof ApiError && error.status === 401) return true;
      await new Promise(resolve => setTimeout(resolve, 500 * 2 ** attempt));
    }
  }
  return false;
}

/** Never repeat a payment or cancellation automatically. Read the booking instead. */
/** A cancellation names the refund it was shown, so less never comes back unannounced. */
export async function change(id: string, action: "checkout" | "cancel", refund?: number | null) {
  const quote = action === "cancel" && refund != null ? `?refund_minor=${refund}` : "";
  try {
    await api(`/v1/bookings/${id}/${action}${quote}`, { method: "POST" });
  } catch (error) {
    if (!(error instanceof ApiError) || !error.uncertain) throw error;
  }
}
