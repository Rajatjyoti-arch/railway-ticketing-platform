import { useState } from "react";
import { api, type Profile } from "./api";
import { Status } from "./pages";
import { ProgressButton } from "./ui/progress";
import { go, Link, PageTitle, Problem, useAction, usePath, useSite } from "./state";

/** Follow only addresses inside this site after sign-in. */
export const safeNext = (value: string | null) => {
  if (!value) return "/search";
  const target = new URL(value, location.origin);
  return target.origin === location.origin && value.startsWith("/") ? target.pathname + target.search : "/";
};

export function SignIn() {
  const { config, signIn } = useSite();
  const [creating, setCreating] = useState(false);
  const [sent, setSent] = useState(false);
  const { busy, error, run, setError } = useAction();
  const next = safeNext(new URLSearchParams(usePath().split("?")[1]).get("next"));
  const swap = () => { setCreating(!creating); setSent(false); setError(null); };
  if (sent) return <div className="page narrow">
    <PageTitle page="Check your email">Check your email</PageTitle>
    <div className="panel stack" role="status">
      <p>Open the link we sent to finish. A new address gets a link to confirm it; if you already have an account, the link signs you in so you can set a password.</p>
      <p>Nothing after a few minutes? Look in your spam folder, then try again.</p>
      <button type="button" onClick={swap}>Back to sign in</button>
    </div>
  </div>;
  return <div className="page narrow">
    <PageTitle page={creating ? "Create account" : "Sign in"}>{creating ? "Create your account" : "Sign in"}</PageTitle>
    <form onSubmit={event => {
      event.preventDefault();
      const body = Object.fromEntries(new FormData(event.currentTarget));
      void run(async () => {
        if (creating && config?.email) {
          await api("/v1/auth/register", { method: "POST", body });
          setSent(true);
          return;
        }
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
      <ProgressButton busy={busy} note={creating ? "Creating your account" : "Signing in"}>{creating ? "Create account" : "Sign in"}</ProgressButton>
    </form>
    <div className="actions"><button type="button" className="quiet" onClick={swap}>{creating ? "I already have an account" : "Create an account"}</button>
      {config?.email && !creating && <Link href="/forgot-password">Forgot your password?</Link>}</div>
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

export function ForgotPassword() {
  const [sent, setSent] = useState(false);
  const { busy, error, run } = useAction();
  return <div className="page narrow">
    <PageTitle page="Forgot password">{sent ? "Check your email" : "Reset your password"}</PageTitle>
    {sent ? <div className="panel stack" role="status"><p>If that address has an account, a link is on its way. It works once, for 30 minutes.</p>
        <p>Nothing after a few minutes? Look in your spam folder, then ask again.</p>
        <button type="button" onClick={() => setSent(false)}>Use another address</button></div>
      : <form onSubmit={event => {
        event.preventDefault();
        const body = Object.fromEntries(new FormData(event.currentTarget));
        void run(async () => { await api("/v1/auth/forgot-password", { method: "POST", body }); setSent(true); });
      }}>
        <p>Enter your email address and we will send you a link to choose a new one.</p>
        <label>Email<input name="email" type="email" required maxLength={254} autoComplete="email" /></label>
        <Problem error={error} />
        <button className="primary" disabled={busy}>Send link</button>
      </form>}
  </div>;
}

/** The part after # never leaves the browser until the person acts on the page. */
const linkToken = () => /^#([0-9a-f]{64})$/.exec(location.hash)?.[1] ?? null;

export function NewPassword() {
  const { signIn } = useSite();
  const [token] = useState(linkToken);
  const { busy, error, run } = useAction();
  if (!token || error?.code === "link_expired") return <BadLink again="/forgot-password" />;
  return <div className="page narrow">
    <PageTitle page="New password">Choose a new password</PageTitle>
    <form onSubmit={event => {
      event.preventDefault();
      const body = { token, new: new FormData(event.currentTarget).get("new") };
      void run(async () => {
        const result = await api<{ token: string; profile: Profile }>("/v1/auth/new-password", { method: "POST", body });
        signIn(result.token, result.profile);
        go("/trips", true);
      });
    }}>
      <label>New password<input name="new" type="password" required minLength={10} maxLength={128} autoComplete="new-password" aria-describedby="new-help" /></label>
      <p id="new-help" className="hint">Use at least 10 characters. Every other device will be signed out.</p>
      <Problem error={error} />
      <button className="primary" disabled={busy}>Save password</button>
    </form>
  </div>;
}

/** Asks for a click, because mail scanners open links before people do. */
export function ConfirmEmail() {
  const { profile, reload } = useSite();
  const [token] = useState(linkToken);
  const [done, setDone] = useState(false);
  const { busy, error, run } = useAction();
  if (!token || error?.code === "link_expired") return <BadLink again={null} />;
  return <div className="page narrow">
    <PageTitle page="Confirm email">{done ? "Your email is confirmed" : "Confirm your email address"}</PageTitle>
    <div className="panel stack">
      {done ? <><p>You can book seats now, and your tickets will arrive by email.</p>
          <button type="button" className="primary" onClick={() => go(profile ? "/search" : "/sign-in", true)}>{profile ? "Find a train" : "Sign in"}</button></>
        : <><p>Press the button to finish.</p><Problem error={error} />
          <button type="button" className="primary" disabled={busy} onClick={() => void run(async () => {
            await api("/v1/auth/confirm-email", { method: "POST", body: { token } });
            setDone(true);
            reload();
          })}>Confirm email address</button></>}
    </div>
  </div>;
}

function BadLink({ again }: { again: string | null }) {
  return <Status art="ticket" page="Link expired" title="This link no longer works">
    <p>It may have expired, or it was already used.</p>
      {again ? <button type="button" className="primary" onClick={() => go(again, true)}>Send a new link</button>
        : <><p>If your address is not confirmed yet, sign in and we can send a new link.</p>
          <button type="button" className="primary" onClick={() => go("/trips", true)}>Go to my account</button></>}</Status>;
}

/** Shown until the address is confirmed, on sites that send email. */
export function UnconfirmedEmail() {
  const { profile, config, reload } = useSite();
  const [sent, setSent] = useState(false);
  const { busy, error, run } = useAction();
  if (!config?.email || !profile?.email || profile.email_confirmed) return null;
  return <div className="panel stack">
    <h2>Confirm your email first</h2>
    <p>We sent a link to {profile.email}. Open it, then come back here to book.</p>
    <p role="status">{sent && "If the last one is more than two minutes old, a new link is on its way."}</p>
    <Problem error={error} />
    <div className="actions"><button type="button" className="primary" onClick={reload}>I have confirmed it</button>
      <button type="button" disabled={busy} onClick={() => void run(async () => { await api("/v1/me/confirm-email", { method: "POST" }); setSent(true); })}>Send the link again</button></div>
  </div>;
}
