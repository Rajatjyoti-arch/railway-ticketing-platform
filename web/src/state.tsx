import { createContext, useCallback, useContext, useEffect, useRef, useState, type AnchorHTMLAttributes, type ReactNode } from "react";
import { api, ApiError, session, type Config, type Profile, type Station } from "./api";

/* Navigation */
export function go(to: string, replace = false) {
  history[replace ? "replaceState" : "pushState"](null, "", to);
  dispatchEvent(new PopStateEvent("popstate"));
  scrollTo(0, 0);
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

/** Each page names itself and moves focus there, as a full page load would. */
export function PageTitle({ children, page }: { children: ReactNode; page: string }) {
  const heading = useRef<HTMLHeadingElement>(null);
  useEffect(() => { document.title = `${page} | Railpass`; }, [page]);
  useEffect(() => { heading.current?.focus({ preventScroll: true }); }, []);
  return <h1 ref={heading} tabIndex={-1}>{children}</h1>;
}

/* Signed-in passenger and site data */
interface Site {
  config: Config | null; stations: Station[]; profile: Profile | null; ready: boolean; siteError: string | null;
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
      api<{ stations: Station[] }>("/v1/stations").then(data => setStations(data.stations)),
      identity,
    ]).catch((error: Error) => setSiteError(error.message)).finally(() => setReady(true));
  }, [expire]);
  useEffect(reload, [reload]);
  const signIn = useCallback((token: string, next: Profile) => { session.token = token; setProfile(next); }, []);
  const signOut = useCallback(async () => {
    // The request already carries the token. Forget it here without waiting for an answer.
    const revoked = api("/v1/session", { method: "DELETE" }).catch(() => undefined);
    expire();
    sessionStorage.clear();
    await revoked;
  }, [expire]);
  return <SiteContext value={{ config, stations, profile, ready, siteError, signIn, signOut, expire, reload }}>{children}</SiteContext>;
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
