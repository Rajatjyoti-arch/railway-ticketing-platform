// All booking decisions come from the API. The tab stores a short-lived
// sandbox session and the exact command to replay after a lost response.
const $ = id => document.getElementById(id);
const form = $("search"), sheet = $("sheet");
const stations = { NDLS: "New Delhi", CNB: "Kanpur", PRYJ: "Prayagraj", HWH: "Howrah" };
const services = ["Ganga Express", "Eastern Mail", "Sunset Rajdhani"];
const nameOf = code => services[Math.floor((Number(code.slice(-1)) - 1) / 2)] || code;
const coach = { SL: "Sleeper", "3A": "AC 3 Tier", "2A": "AC 2 Tier" };
const india = { timeZone: "Asia/Kolkata" };
const day = date => new Date(date).toLocaleDateString("sv-SE", india);
const short = date => new Date(date).toLocaleDateString("en-GB", { ...india, day: "numeric", month: "short", weekday: "short" });
const time = date => new Date(date).toLocaleTimeString("en-GB", { ...india, hour: "2-digit", minute: "2-digit" });
const fare = n => "₹" + n * 100;
const human = text => text.toLowerCase().replaceAll("_", " ");
const trips = () => location.hash === "#trips";
let generation = 0, searchData, journeys = [], dialogVersion = 0;
let session = sessionStorage.getItem("guest");
let busy = false;

function node(tag, text = "", style = "") {
  const element = document.createElement(tag);
  element.className = style;
  element.textContent = text;
  return element;
}
function block(...children) {
  const item = node("div");
  item.append(...children);
  return item;
}
function button(label, fn, style = "") {
  const item = node("button", label, style);
  item.type = "button";
  item.onclick = fn;
  return item;
}
function details(rows) {
  const list = node("dl");
  for (const [key, value] of rows) list.append(node("dt", key), node("dd", value));
  return list;
}
function modal(tag, title, content, actions = []) {
  dialogVersion++;
  $("tag").textContent = tag;
  $("title").textContent = title;
  $("content").replaceChildren(content);
  $("actions").replaceChildren(...actions);
  $("feedback").textContent = "";
  $("feedback").setAttribute("role", "status");
  if (!sheet.open) sheet.showModal();
  ($("actions").querySelector("[autofocus]") || $("title")).focus();
}
function goTrips() {
  sheet.close();
  if (trips()) historyView();
  else location.hash = "trips";
}
function forget() {
  sessionStorage.removeItem("guest");
  sessionStorage.removeItem("checkBooking");
  sessionStorage.removeItem("pending");
  session = null;
}
function resetGuest() {
  forget();
  sheet.close();
  if (trips()) historyView();
}
function expiredSession() {
  modal("Session ended", "Your guest session expired", node("p",
    "Starting over clears this tab’s pending requests. No booking will be submitted under the new guest."),
    [button("Start over", resetGuest, "primary")]);
}
function errorText(error) {
  if (error.status === 401) return "This guest session has ended. Start a new demo from the guide.";
  if (error.status === 429) return "Too many requests. Wait a moment and try again.";
  if (error.code === "admission_required") return "Your admission expired or was already used. Check My trips before retrying.";
  if (error.code === "inventory_unavailable") return "Availability changed. Search again to check the waitlist.";
  if (!error.status || error.status >= 500) return "Connection interrupted. Reconnect and retry, or check My trips.";
  return error.message;
}
async function api(path, options = {}) {
  const { method = "GET", body, headers, stream = false } = options;
  const response = await fetch(path, {
    method, cache: "no-store", signal: AbortSignal.timeout(stream ? 35000 : 9000),
    headers: {
      ...(session && { Authorization: "Bearer " + session }),
      ...(body && { "Content-Type": "application/json" }), ...headers
    },
    body: body && JSON.stringify(body)
  });
  if (!response.ok) {
    const detail = await response.json().catch(() => ({}));
    throw Object.assign(new Error(detail.message || "This request could not be completed."), { status: response.status, code: detail.code });
  }
  if (stream) return response.body;
  if (response.status !== 204) return response.json();
}
async function login() {
  if (session) return;
  const result = await api("/demo/session", { method: "POST", headers: { "X-Rail-Demo": "1" } });
  sessionStorage.setItem("guest", result.token);
  session = result.token;
}

function readSearch() {
  return Object.fromEntries(new FormData(form));
}
async function search() {
  const epoch = ++generation;
  const input = readSearch();
  const { from, to, origin_date, quota } = input;
  $("origin").setCustomValidity(from === to ? "Choose two different stations." : "");
  if (!form.reportValidity()) { $("results").replaceChildren(); $("resultsTitle").textContent = "Trains"; $("summary").textContent = "Choose two different stations."; $("sort").disabled = true; return; }
  $("notice").textContent = "";
  $("resultsTitle").textContent = stations[from] + " → " + stations[to];
  $("summary").textContent = "Checking seats…";
  $("results").replaceChildren(...[1, 2, 3].map(() => node("div", "", "placeholder")));
  $("sort").disabled = true;
  try {
    const params = new URLSearchParams({ from, to, origin_date });
    const data = await api("/v1/search?" + params);
    // The public API also knows about operator-provided trains. Only use
    // sandbox timetables and fares in the local passenger walkthrough.
    const runs = data.journeys.filter(r => /^RP1200[1-6]$/.test(r.service_code) && r.departure_at && r.destination_at);
    const items = await Promise.all(runs.map(async r => {
      const params = new URLSearchParams({ from_stop: r.from_stop, to_stop: r.to_stop, class: input.class, quota });
      const result = await api(`/v1/runs/${r.run_id}/availability?${params}`);
      return {
        ...r, left: result.available_seats, queued: result.waitlist_required,
        minutes: (Date.parse(r.destination_at) - Date.parse(r.departure_at)) / 60000,
        opens: quota === "TATKAL" && r.tatkal_opens[input.class]
      };
    }));
    if (epoch !== generation) return;
    searchData = input;
    journeys = items;
    $("summary").textContent = `${items.length} trains · ${short(origin_date)} · ${coach[input.class]} · ${human(quota)}`;
    $("sort").disabled = false;
    renderResults();
  } catch (error) {
    if (epoch !== generation) return;
    $("summary").textContent = errorText(error);
    $("results").replaceChildren(button("Retry search", search));
  }
}

function renderResults() {
  const trip = searchData;
  const key = $("sort").value;
  journeys.sort((a,b) => key === "duration" ? a.minutes - b.minutes :
    key === "seats" ? b.left - a.left : a.departure_at.localeCompare(b.departure_at));
  const cards = journeys.map(run => {
    const card = node("article");
    const label = block(
      node("span", run.service_code + (run.gated ? "  ·  Waiting room" : ""), "code"),
      node("h3", nameOf(run.service_code))
    );
    const track = node("div", "", "track");
    track.append(`${Math.floor(run.minutes / 60)}h ${run.minutes % 60}m`, node("div"), "Direct");
    const clock = (value, station) => {
      const stamp = node("b", time(value));
      if (day(value) !== run.origin_date) stamp.append(node("sup", " +1"));
      return block(stamp, node("small", station));
    };
    const times = block(clock(run.departure_at, trip.from), track, clock(run.destination_at, trip.to));
    times.className = "times";
    const future = run.opens && Date.parse(run.opens) > Date.now();
    const wait = run.queued || run.left < Number(trip.passengers);
    const price = node("p");
    price.append(node("b", fare(trip.passengers)), node("span",
      future ? "Tatkal closed" : run.queued ? "Waitlist open" : `${run.left} seats left`, run.left <= 6 ? "low" : ""));
    const action = button(future ? "Opening" : wait ? "Waitlist" : "Reserve",
      () => review(run, trip, wait, future), wait || future ? "" : "primary");
    const reserve = block(price, action);
    reserve.className = "reserve";
    card.append(label, times, reserve);
    return card;
  });
  $("results").replaceChildren(...(cards.length ? cards : [node("p", "No demo services on this date. Restart the demo to refresh its seven-day timetable.", "empty")]));
}

function review(run, trip, wait, future) {
  const command = {
    key: crypto.randomUUID(), gated: run.gated, wait,
    body: {
      run_id: run.run_id, from_stop: run.from_stop, to_stop: run.to_stop,
      passengers: Number(trip.passengers), class: trip.class, quota: trip.quota
    }
  };
  const description = future ? `Opens ${short(run.opens)} at ${time(run.opens)} IST.` :
    wait ? "No full group available. If seats open up, you’ll have two minutes to check out from My trips." :
    "You’ll have two minutes to check out. No real money will be charged.";
  const action = button(future ? "Close" : wait ? "Join waitlist" : "Hold seats", () => {
    if (future) sheet.close();
    else submit(command);
  }, "primary");
  modal(run.service_code + " · " + nameOf(run.service_code), `${stations[trip.from]} → ${stations[trip.to]}`, block(details([
    ["Departure", `${short(run.departure_at)} · ${time(run.departure_at)}`],
    ["Class", coach[trip.class] + " · " + human(trip.quota)],
    ["Passengers", trip.passengers], ["Group total", fare(trip.passengers)]
  ]), node("p", description)), [action]);
}

// The SSE connection can break before the grant. Rejoining the original
// queue is idempotent. A lost hold response can be replayed even after USED.
async function admission(command) {
  const { run_id, quota } = command.body;
  const path = `/v1/runs/${run_id}/queue`;
  let state = await api(path + "?" + new URLSearchParams({ class: command.body.class, quota }), { method: "POST" });
  if (state.state === "WAITING") {
    $("feedback").textContent = `Waiting room · ticket ${state.ticket}. Keeping your place…`;
    const stream = await api(path + "/events", { stream: true });
    const reader = stream.pipeThrough(new TextDecoderStream()).getReader();
    let buffer = "";
    try {
      while (state.state === "WAITING") {
        const { done, value } = await reader.read();
        if (done) break;
        buffer += value;
        const lines = buffer.split("\n");
        buffer = lines.pop();
        for (const line of lines) if (line.startsWith("data:")) state = JSON.parse(line.slice(5));
      }
    } finally { await reader.cancel(); }
  }
  if (state.state === "USED") return {};
  if (!state.grant) throw new Error("Admission unavailable");
  return { "X-Admission-Grant": state.grant };
}

async function submit(command) {
  const pending = JSON.parse(sessionStorage.getItem("pending"));
  if (pending && !session) return expiredSession();
  if (pending && pending.key !== command.key) {
    showRetry(pending, "Recover the previous request before starting another.");
    return;
  }
  await perform("Reserving your journey…", async () => {
    await login();
    sessionStorage.setItem("pending", JSON.stringify(command));
    const headers = { "Idempotency-Key": command.key };
    if (command.gated) Object.assign(headers, await admission(command));
    const result = await api(command.wait ? "/v1/waitlist" : "/v1/holds", { method: "POST", headers, body: command.body });
    sessionStorage.removeItem("pending");
    if (command.wait) {
      modal("Waitlist", `Ticket ${result.ticket}`, node("p", "We’ll show the seat offer in My trips when space opens up."), [button("My trips", goTrips, "primary")]);
    } else await receipt(result.id);
  }, command);
}

function showRetry(command, message) {
  modal("Booking recovery", "Check your request", node("p", message), [
    button("Retry same request", () => submit(command), "primary"), button("My trips", goTrips)
  ]);
}
async function perform(label, fn, command) {
  if (busy) return;
  busy = true;
  $("feedback").setAttribute("role", "status");
  $("feedback").textContent = label;
  sheet.querySelectorAll("button").forEach(item => { item.disabled = true; });
  try {
    await fn();
  } catch (error) {
    if (error.status === 401) return expiredSession();
    const ambiguous = !error.status || error.status >= 500 || error.status === 429 || error.code === "inventory_busy";
    if (command && !ambiguous) sessionStorage.removeItem("pending");
    const id = sessionStorage.getItem("checkBooking");
    if (ambiguous && id) {
      modal("Booking recovery", "Check booking status", node("p", "We lost the connection. Check the original booking before trying anything else."),
        [button("Check again", () => perform("Checking status…", () => receipt(id)), "primary"), button("My trips", goTrips)]);
    } else if (command && ambiguous && sessionStorage.getItem("pending")) showRetry(command, errorText(error));
    else modal("Railpass", "Check your trip", node("p", errorText(error)), [button("My trips", goTrips, "primary"), button("Close", () => sheet.close())]);
  } finally {
    sheet.querySelectorAll("button").forEach(item => { item.disabled = false; });
    busy = false;
  }
}
sheet.oncancel = e => { if (busy) e.preventDefault(); };
sheet.onclose = () => { dialogVersion++; if (!trips()) search(); else historyView(); };

// On an ambiguous POST, recover by reading the original booking. Do not
// automatically resubmit money movement or a destructive action.
async function changeBooking(id, action) {
  sessionStorage.setItem("checkBooking", id);
  try {
    await api(`/v1/bookings/${id}/${action}`, { method: "POST" });
  } catch (error) {
    if (error.status && error.status < 500) {
      sessionStorage.removeItem("checkBooking");
      throw error;
    }
  }
  await receipt(id);
}
function cancellation(record, waiting = false) {
  const keep = button("Keep trip", () => sheet.close(), "primary");
  keep.autofocus = true;
  modal("Confirm cancellation", waiting ? "Leave the waitlist?" : "Cancel this trip?",
    node("p", "This releases your place and can’t be undone. Any captured demo payment will be refunded."),
    [keep, button("Yes, cancel", () => perform("Cancelling…", async () => {
      if (!waiting) return changeBooking(record.id, "cancel");
      await api(`/v1/waitlist/${record.id}/cancel`, { method: "POST" });
      sheet.close();
    }), "danger")]);
}

async function receipt(id) {
  const status = await api("/v1/me/trips");
  if (sessionStorage.getItem("checkBooking") === id) sessionStorage.removeItem("checkBooking");
  const record = status.bookings.find(b => b.id === id);
  if (!record) return goTrips();
  const held = record.state === "HELD";
  const paid = record.state === "CONFIRMED";
  const actionable = held && !record.payment && Date.parse(record.expires_at) > Date.parse(status.as_of);
  const title = paid ? "Booking confirmed" : actionable ? "Seats held" : held ? "Checking booking" : "Trip " + human(record.state);
  const rows = [
    ["Route", record.origin + " → " + record.destination],
    ["Departure", short(record.departure_at) + " · " + time(record.departure_at)],
    ["Class", coach[record.class] + " · " + human(record.quota)],
    ["Passengers", record.passengers],
    [record.shared_berth ? "Shared places" : "Seats", record.seat_numbers.join(", ")],
    ["Demo fare", fare(record.passengers)],
    ["Payment", record.payment ? human(record.payment) : "No charge"]
  ];
  const actions = [];
  if (actionable) actions.push(button("Pay " + fare(record.passengers) + " · Simulate", () => perform("Processing demo payment…", async () => {
    await changeBooking(id, "checkout");
  }), "primary"));
  if (!actionable) actions.push(button("My trips", goTrips, "primary"));
  if (held || paid) actions.push(button(held ? "Release hold" : "Cancel trip", () => cancellation(record), "danger"));
  modal(record.service_code + " · " + nameOf(record.service_code), title,
    block(details(rows), node("small", "Booking " + record.id)), actions);
  const version = dialogVersion;
  const end = performance.now() + Date.parse(record.expires_at) - Date.parse(status.as_of);
  if (actionable) {
    $("feedback").setAttribute("role", "timer");
    const countdown = () => {
      if (!sheet.open || dialogVersion !== version || busy && performance.now() >= end) return;
      const seconds = Math.ceil((end - performance.now()) / 1000);
      if (seconds <= 0) return reload();
      $("feedback").textContent = `Hold expires in ${Math.floor(seconds / 60)}m ${seconds % 60}s`;
      setTimeout(countdown, 1000);
    };
    countdown();
  } else if (held || ["PENDING", "REFUND_PENDING"].includes(record.payment)) {
    setTimeout(reload, 1200);
  }
  async function reload() {
    if (!sheet.open || version !== dialogVersion || busy) return;
    await perform("Checking status…", () => receipt(id));
  }
}

async function historyView() {
  const epoch = ++generation;
  $("notice").textContent = "";
  const list = $("history");
  list.replaceChildren(node("div", "", "placeholder"));
  try {
    const data = session ? await api("/v1/me/trips") : { waiting: [], bookings: [] };
    if (epoch !== generation) return;
    const items = [...data.waiting, ...data.bookings].map(record => {
      const waiting = !record.state;
      const card = node("article");
      card.append(
        block(node("h3", record.origin + " → " + record.destination), node("p", nameOf(record.service_code))),
        block(node("b", short(record.origin_date)), node("p", coach[record.class] + " · " + record.passengers + " pax")),
        block(node("span", waiting ? "Waitlist #" + record.ticket : record.state, "state"), node("p", record.payment ? human(record.payment) : "No charge")),
        waiting ? button("Leave waitlist", () => cancellation(record, true)) :
          button("View trip", () => { modal("Railpass", "Your trip", node("p", "Loading…")); perform("Checking status…", () => receipt(record.id)); })
      );
      return card;
    });
    list.replaceChildren(...(items.length ? items : [node("p", "No journeys yet. Find a train to reserve your first seats.", "empty")]));
    if (sessionStorage.getItem("pending")) list.prepend(button("Recover last request", () => submitFromHistory()));
    if (data.waiting.length || data.bookings.some(b => b.state === "HELD" || b.payment?.endsWith("PENDING"))) {
      setTimeout(() => {
        if (epoch === generation && trips() && !sheet.open && !list.contains(document.activeElement)) historyView();
      }, 5000);
    }
  } catch (error) {
    if (epoch !== generation) return;
    list.replaceChildren(node("p", errorText(error), "empty"));
    if (error.status === 401) list.append(button("Start over", resetGuest));
  }
}
function submitFromHistory() {
  const pending = JSON.parse(sessionStorage.getItem("pending"));
  if (pending) showRetry(pending, "Recover your original request with the same reservation key.");
}

$("help").onclick = () => {
  const reset = button("End guest session", () => perform("Ending session…", async () => {
    try { await api("/v1/session", { method: "DELETE" }); }
    catch (error) { if (error.status !== 401) throw error; }
    resetGuest();
  }), "danger");
  modal("Local sandbox", "How it works", block(
    node("p", "Search by the date the train leaves its first station. A +1 means the next day. Every class costs ₹100 per passenger in this simulation."),
    node("p", "The evening service uses a live waiting room with one booking per guest. Tatkal opens the day before departure at 10 AM for AC and 11 AM for Sleeper."),
    node("p", "This tab uses a one-hour guest session. Closing the tab or ending your session loses access to its trips. Cancel unwanted trips first.")
  ), [button("Got it", () => sheet.close(), "primary"), ...(session ? [reset] : [])]);
};
for (const [code, label] of Object.entries(stations)) {
  $("origin").add(new Option(label, code));
  $("destination").add(new Option(label, code));
}
$("destination").value = "HWH";
for (let i = 1; i <= 7; i++) {
  const date = day(Date.now() + i * 86400000);
  $("date").add(new Option(short(date), date));
}
function updatePassengers() {
  const maximum = form.elements.quota.value === "TATKAL" ? 4 : 6;
  const chosen = Math.min(Number($("people").value || 1), maximum);
  $("people").replaceChildren();
  for (let i = 1; i <= maximum; i++) $("people").add(new Option(i + (i === 1 ? " adult" : " adults"), String(i)));
  $("people").value = chosen;
}
updatePassengers();
$("swap").onclick = () => {
  [$("origin").value, $("destination").value] = [$("destination").value, $("origin").value];
  search();
};
form.onchange = () => { updatePassengers(); search(); };
form.onsubmit = event => { event.preventDefault(); search(); };
$("sort").onchange = renderResults;
function route() {
  const viewing = trips();
  $("find").hidden = viewing;
  $("trips").hidden = !viewing;
  $("tripLink").removeAttribute("aria-current");
  $("findLink").removeAttribute("aria-current");
  $(viewing ? "tripLink" : "findLink").setAttribute("aria-current", "page");
  document.title = "Railpass · " + (viewing ? "My trips" : "Find a train");
  if (viewing) historyView();
  else search();
}
$("refresh").onclick = historyView;
window.addEventListener("hashchange", route);
window.addEventListener("online", route);
window.addEventListener("offline", () => { $("notice").textContent = "You’re offline. Reconnect to check your trip."; });
route();
const interrupted = sessionStorage.getItem("checkBooking");
if (interrupted && session) {
  modal("Booking recovery", "Checking your trip", node("p", "Restoring the last booking…"));
  perform("Checking status…", () => receipt(interrupted));
} else submitFromHistory();
