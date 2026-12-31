import { useEffect, useRef, useState } from "react";
import { rupees } from "./format";
import { Problem } from "./state";
import { ProgressButton } from "./ui/progress";

// Stripe requires its script to come from its own address. Keep this on the same
// release train as API_VERSION in crates/api/src/stripe.rs.
const SCRIPT = "https://js.stripe.com/endive/stripe.js";

interface Elements { create(kind: "payment"): { mount(node: HTMLElement): void; destroy(): void; on(event: "ready" | "loaderror", run: () => void): void } }
interface StripeClient {
  elements(options: { clientSecret: string; appearance: object }): Elements;
  confirmPayment(options: { elements: Elements; confirmParams: { return_url: string }; redirect: "if_required" }):
    Promise<{ error?: { message?: string } }>;
}
declare global { interface Window { Stripe?: (key: string) => StripeClient } }

let loading: Promise<void> | undefined;
function load() {
  loading ??= new Promise<void>((resolve, reject) => {
    const script = document.createElement("script");
    script.src = SCRIPT;
    script.onload = () => resolve();
    script.onerror = () => { loading = undefined; script.remove(); reject(new Error("blocked")); };
    document.head.append(script);
  });
  return loading;
}

/** The card fields are Stripe's own page in a frame. This site never sees the number. */
export function CardForm({ publishableKey, secret, amount, onApproved }: {
  publishableKey: string; secret: string; amount: number; onApproved: () => Promise<void>;
}) {
  const place = useRef<HTMLDivElement>(null);
  const form = useRef<{ stripe: StripeClient; elements: Elements } | null>(null);
  const [state, setState] = useState<"loading" | "ready" | "sending" | "failed">("loading");
  const [error, setError] = useState<{ message: string } | null>(null);
  const [attempt, setAttempt] = useState(0);
  useEffect(() => {
    let current = true;
    let remove = () => {};
    const fail = () => { if (current) { setState("failed"); setError({ message: "The card form could not load. Check your network or content blocker, then try again." }); } };
    setState("loading");
    setError(null);
    load().then(() => {
      if (!current || !place.current || !window.Stripe) return;
      const stripe = window.Stripe(publishableKey);
      const elements = stripe.elements({ clientSecret: secret, appearance: { variables: { colorPrimary: "#0071e3", colorText: "#1d1d1f", borderRadius: "12px" } } });
      const field = elements.create("payment");
      field.on("ready", () => { if (current) setState("ready"); });
      field.on("loaderror", fail);
      field.mount(place.current);
      form.current = { stripe, elements };
      remove = () => field.destroy();
    }, fail);
    return () => { current = false; form.current = null; remove(); };
  }, [publishableKey, secret, attempt]);

  return <form onSubmit={async event => {
    event.preventDefault();
    if (!form.current || state !== "ready") return;
    setState("sending");
    setError(null);
    const { stripe, elements } = form.current;
    const result = await stripe.confirmPayment({ elements, confirmParams: { return_url: location.href }, redirect: "if_required" })
      .catch(() => ({ error: { message: "The connection dropped. Check your network, then try again." } }));
    if (result.error) {
      setState("ready");
      setError({ message: result.error.message ?? "The card was not accepted. Check the details or use another card." });
    } else await onApproved();
  }}>
    <div ref={place} className="card-field" />
    <Problem error={error} />
    {state === "failed" ? <button type="button" onClick={() => setAttempt(n => n + 1)}>Load card form again</button>
      : <ProgressButton busy={state === "sending"} note="Checking your card" disabled={state !== "ready"}>Pay {rupees(amount)}</ProgressButton>}
    <p className="hint">Your card is charged only if your seats are still held. Card details go directly to Stripe.</p>
  </form>;
}
