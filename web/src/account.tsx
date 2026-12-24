import { useState } from "react";
import { api, type Profile } from "./api";
import { go, PageTitle, Problem, useAction, usePath, useSite } from "./state";

/** Follow only addresses inside this site after sign-in. */
export const safeNext = (value: string | null) => {
  if (!value) return "/";
  const target = new URL(value, location.origin);
  return target.origin === location.origin && value.startsWith("/") ? target.pathname + target.search : "/";
};

export function SignIn() {
  const { config, signIn } = useSite();
  const [creating, setCreating] = useState(false);
  const { busy, error, run, setError } = useAction();
  const next = safeNext(new URLSearchParams(usePath().split("?")[1]).get("next"));
  const swap = () => { setCreating(!creating); setError(null); };
  return <div className="page narrow">
    <PageTitle page={creating ? "Create account" : "Sign in"}>{creating ? "Create your account" : "Sign in"}</PageTitle>
    <form onSubmit={event => {
      event.preventDefault();
      const body = Object.fromEntries(new FormData(event.currentTarget));
      void run(async () => {
        const result = await api<{ token: string; profile: Profile }>(`/v1/auth/${creating ? "register" : "login"}`, { method: "POST", body });
        signIn(result.token, result.profile);
        go(next, true);
      });
    }}>
      {creating && <label>Full name<input name="name" required minLength={2} maxLength={80} autoComplete="name" /></label>}
      <label>Email<input name="email" type="email" required maxLength={254} autoComplete="email" /></label>
      <label>Password<input name="password" type="password" required minLength={creating ? 10 : 1} maxLength={128}
        autoComplete={creating ? "new-password" : "current-password"} aria-describedby={creating ? "password-help" : undefined} /></label>
      {creating && <p id="password-help" className="hint">Use at least 10 characters. A few unrelated words work well.</p>}
      <Problem error={error} />
      <button className="primary" disabled={busy}>{creating ? "Create account" : "Sign in"}</button>
    </form>
    <p><button type="button" className="quiet" onClick={swap}>{creating ? "I already have an account" : "Create an account"}</button></p>
    {config?.demo && <div className="notice"><p>This is a demo with made-up trains.</p>
      <button type="button" disabled={busy} onClick={() => void run(async () => {
        const { token } = await api<{ token: string }>("/demo/session", { method: "POST", headers: { "X-Rail-Demo": "1" } });
        signIn(token, await api<Profile>("/v1/me", { headers: { Authorization: `Bearer ${token}` } }));
        go(next, true);
      })}>Continue as a guest</button></div>}
  </div>;
}

export function ChangePassword() {
  const { signIn } = useSite();
  const [open, setOpen] = useState(false);
  const [done, setDone] = useState(false);
  const { busy, error, run } = useAction();
  return <section className="settings"><h2>Password</h2>
    <p role="status">{done && "Password changed. Every other device is signed out."}</p>
    {!open ? <button type="button" onClick={() => { setOpen(true); setDone(false); }}>Change password</button>
      : <form onSubmit={event => {
        event.preventDefault();
        const body = Object.fromEntries(new FormData(event.currentTarget));
        void run(async () => {
          const result = await api<{ token: string; profile: Profile }>("/v1/me/password", { method: "PUT", body });
          signIn(result.token, result.profile);
          setOpen(false);
          setDone(true);
        });
      }}>
        <label>Current password<input name="current" type="password" required maxLength={128} autoComplete="current-password" /></label>
        <label>New password<input name="new" type="password" required minLength={10} maxLength={128} autoComplete="new-password" /></label>
        <Problem error={error} />
        <button className="primary" disabled={busy}>Change password</button>
      </form>}
  </section>;
}
