import "@fontsource-variable/hanken-grotesk";
import { StrictMode, useEffect, useState } from "react";
import { createRoot } from "react-dom/client";
import { ConfirmEmail, ForgotPassword, NewPassword, SignIn } from "./account";
import { Admin } from "./admin";
import { Book, Recover } from "./book";
import { Bones, Guard, NotFound, SiteDown } from "./pages";
import { isNowhere, isSearch, Search } from "./search";
import { go, Link, SiteProvider, usePath, useSite } from "./state";
import { Trip, TripList } from "./trips";
import "./style.css";
import { useGlide } from "./ui/glide";
import { Menu } from "./ui/menu";
import "./ui/ui.css";

/* Tell screen readers a field is wrong at the moment it is marked on screen, and not before. */
const mark = (event: Event) => {
  const field = event.target;
  // The station boxes manage their own state.
  if (!(field instanceof HTMLInputElement) || field.getAttribute("role") === "combobox") return;
  field.setAttribute("aria-invalid", String(event.type === "invalid" || field.matches(":user-invalid")));
};
for (const type of ["focusin", "input", "change", "focusout", "invalid"]) document.addEventListener(type, mark, true);

function Page({ path }: { path: string }) {
  const { stations } = useSite();
  if (isNowhere(path, stations)) return <NotFound />;
  if (isSearch(path)) return <Search />;
  if (path === "/book") return <Book />;
  if (path === "/recover") return <Recover />;
  if (path === "/trips") return <TripList />;
  if (path === "/sign-in") return <SignIn />;
  if (path === "/forgot-password") return <ForgotPassword />;
  if (path === "/new-password") return <NewPassword />;
  if (path === "/confirm-email") return <ConfirmEmail />;
  if (path === "/admin") return <Admin />;
  const trip = /^\/trip\/([0-9a-f-]{36})$/.exec(path);
  return trip ? <Trip key={trip[1]} id={trip[1]!} /> : <NotFound />;
}

function App() {
  const full = usePath(), path = full.split("?")[0]!;
  const { ready, profile, signOut, siteError, reload, config, signOutProblem } = useSite();
  const [online, setOnline] = useState(navigator.onLine);
  useEffect(() => {
    const update = () => setOnline(navigator.onLine);
    addEventListener("online", update);
    addEventListener("offline", update);
    return () => { removeEventListener("online", update); removeEventListener("offline", update); };
  }, []);
  const nav = useGlide<HTMLElement>(":scope > [aria-current]");
  const tab = (href: string, text: string) => <Link href={href} aria-current={path === href ? "page" : undefined}>{text}</Link>;
  return <>
    <a className="skip" href="#main">Skip to content</a>
    <header className={full === "/" ? "site dark" : "site"}>
      <Link href="/" className="brand">Railpass</Link>
      <nav aria-label="Main" ref={nav}>{tab("/search", "Find a train")}{tab("/trips", "My trips")}
        {profile ? <Menu label={<><span className="menu-name">{profile.name.split(" ")[0]}</span><svg viewBox="0 0 12 12" aria-hidden="true"><path d="m2.5 4.5 3.5 3.5 3.5-3.5" /></svg></>} name={`${profile.name.split(" ")[0]}, account menu`}>
          <p><b>{profile.name}</b>{profile.email && <span>{profile.email}</span>}</p>
          <Link href="/trips">Trips and password</Link>
          {profile.is_admin && <Link href="/admin">Administration</Link>}
          <button type="button" onClick={() => { void signOut(); go("/"); }}>Sign out</button></Menu> : tab("/sign-in", "Sign in")}</nav>
    </header>
    {!online && <p className="offline" role="status">You are offline. Seats and trips will update when you reconnect.</p>}
    {signOutProblem && <p className="offline" role="alert">You are signed out here, but the server did not confirm it. The session ends by itself within an hour.</p>}
    <main id="main" tabIndex={-1}>
      {siteError ? <SiteDown message={siteError} retry={reload} />
        : ready || isSearch(path) ? <Guard key={isSearch(path) ? "search" : path}><Page path={path} /></Guard> : <div className="page"><Bones kind="lines" /></div>}
    </main>
    <footer className="site-foot"><p>{config?.demo ? "Demo site with made-up trains and fares." : "Test site. Fares are samples."}{config?.payments === "simulated" && " Payments are simulated."} Times are India time. Not connected to Indian Railways or IRCTC. Train pictures were made with AI.</p></footer>
  </>;
}

// Shows a page of our own when the network or the server is gone.
if (import.meta.env.PROD) void navigator.serviceWorker?.register("/worker.js").catch(() => {});

createRoot(document.getElementById("root")!).render(<StrictMode><SiteProvider><App /></SiteProvider></StrictMode>);
