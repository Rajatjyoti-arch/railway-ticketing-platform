import { createContext, useCallback, useContext, useEffect, useRef, useState, type AnchorHTMLAttributes, type ReactNode } from "react";
import { api, ApiError, pending, revoke, session, type Config, type Profile, type Station } from "./api";

/* Navigation */
export function go(to: string, replace = false, stay = false) {
  history[replace ? "replaceState" : "pushState"](null, "", to);
  dispatchEvent(new PopStateEvent("popstate"));
  if (!stay) scrollTo(0, 0);
}
export function usePath() {
  const read = () => location.pathname + location.search;
  const [path, setPath] = useState(read);
  useEffect(() => {
    const update = () => setPath(read());
    addEventListener("popstate", update);
    return () => removeEventListener("popstate", update);
  }, []);
  return path;
}
export function Link({ href, onClick, ...rest }: AnchorHTMLAttributes<HTMLAnchorElement> & { href: string }) {
  return <a href={href} {...rest} onClick={event => {
    onClick?.(event);
    if (event.metaKey || event.ctrlKey || event.shiftKey || event.button) return;
    event.preventDefault();
    go(href);
  }} />;
}

const named = (kind: "name" | "property", key: string) => {
  const found = document.head.querySelector<HTMLMetaElement>(`meta[${kind}="${key}"]`);
  if (found) return found;
  const made = document.createElement("meta");
  made.setAttribute(kind, key);
  document.head.append(made);
  return made;
};
/** What the browser tab, search engines and shared links say. Only pages with a description are public. */
export function useHead(title: string, about?: { description: string; address: string }) {
  const { description, address } = about ?? {};
  useEffect(() => {
    document.title = `${title} | Railpass`;
    named("name", "robots").content = address === undefined ? "noindex" : "index, follow";
    let link = document.head.querySelector<HTMLLinkElement>("link[rel=canonical]");
    if (address === undefined) { link?.remove(); return; }
    if (!link) { link = document.createElement("link"); link.rel = "canonical"; document.head.append(link); }
    link.href = location.origin + address;
    named("name", "description").content = named("property", "og:description").content = description!;
    named("property", "og:title").content = title;
    named("property", "og:url").content = link.href;
  }, [title, description, address]);
}

/** Each page names itself and moves focus there, as a full page load would. */
export function PageTitle({ children, page }: { children: ReactNode; page: string }) {
  const heading = useRef<HTMLHeadingElement>(null);
  useHead(page);
  useEffect(() => { heading.current?.focus({ preventScroll: true }); }, []);
  return <h1 ref={heading} tabIndex={-1}>{children}</h1>;
}

/* Signed-in passenger and site data */
interface Site {
  config: Config | null; stations: Station[]; profile: Profile | null; ready: boolean; siteError: string | null;
  /** Set when a sign-out could not be confirmed by the server. */
  signOutProblem: boolean;
  signIn: (token: string, profile: Profile) => void; signOut: () => Promise<void>; expire: () => void; reload: () => void;
}
const SiteContext = createContext<Site | null>(null);
export const useSite = () => useContext(SiteContext)!;

export function SiteProvider({ children }: { children: ReactNode }) {
  const [config, setConfig] = useState<Config | null>(null);
  const [stations, setStations] = useState<Station[]>([]);
  const [profile, setProfile] = useState<Profile | null>(null);
  const [ready, setReady] = useState(false);
  const [siteError, setSiteError] = useState<string | null>(null);
  const expire = useCallback(() => { session.token = null; setProfile(null); }, []);
  const reload = useCallback(() => {
    setSiteError(null);
    const identity = session.token
      ? api<Profile>("/v1/me").then(setProfile, error => {
          if (error instanceof ApiError && error.status === 401) expire();
          else throw error;
        })
      : Promise.resolve();
    Promise.all([
      api<Config>("/v1/config").then(setConfig),
      // The list is public, large and rarely changes.
      api<{ stations: Station[] }>("/v1/stations", { cache: "default", token: null }).then(data => setStations(data.stations)),
      identity,
    ]).catch((error: Error) => setSiteError(error.message)).finally(() => setReady(true));
  }, [expire]);
  useEffect(reload, [reload]);
  const [signOutProblem, setSignOutProblem] = useState(false);
  const signIn = useCallback((token: string, next: Profile) => {
    // Leave nothing from an earlier passenger for the next person in this tab.
    const left = pending.get();
    if (left && left.owner !== (next.email ?? token)) { pending.clear(); sessionStorage.removeItem("choice"); }
    session.token = token;
    setSignOutProblem(false);
    setProfile(next);
  }, []);
  const signOut = useCallback(async () => {
    const token = session.token;
    expire();
    sessionStorage.clear();
    setSignOutProblem(token !== null && !(await revoke(token)));
  }, [expire]);
  return <SiteContext value={{ config, stations, profile, ready, siteError, signOutProblem, signIn, signOut, expire, reload }}>{children}</SiteContext>;
}

/** Runs one action at a time and reports its failure beside the control. */
export function useAction() {
  const { expire } = useSite();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<ApiError | null>(null);
  const running = useRef(false);
  const run = useCallback(async (work: () => Promise<void>) => {
    if (running.current) return;
    running.current = true;
    setBusy(true);
    setError(null);
    try {
      await work();
    } catch (cause) {
      const failure = cause instanceof ApiError ? cause : new ApiError("Something went wrong on this page. Reload it, then try again.", 400);
      if (!(cause instanceof ApiError)) console.error(cause);
      if (failure.status === 401 && failure.code !== "login_failed") expire();
      setError(failure);
    } finally {
      running.current = false;
      setBusy(false);
    }
  }, [expire]);
  return { busy, error, run, setError };
}

export function Problem({ error, children }: { error: { message: string } | null; children?: ReactNode }) {
  return <div role="alert">{error && <div className="problem"><p>{error.message}</p>{children}</div>}</div>;
}
