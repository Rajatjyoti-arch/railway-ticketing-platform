import { Component, type ReactNode } from "react";
import { go, PageTitle } from "./state";

/* One line of track carries every small picture, so the pages without content still belong together. */
const pictures = {
  /** The line stops at a buffer: there is nothing further on. */
  end: <><path className="rail" d="M0 104h196M0 116h196" /><path className="tie" d="M20 100v20M56 100v20M92 100v20M128 100v20M164 100v20" />
    <path className="solid" d="M196 120V62h10v58z" /><path className="accent" d="M184 60h34v18h-34z" /><path className="strong" d="M206 78l26 40" /></>,
  /** A signal at danger. */
  signal: <><path className="rail" d="M0 104h240M0 116h240" /><path className="tie" d="M20 100v20M56 100v20M92 100v20M164 100v20M200 100v20" /><path className="strong" d="M130 120V66" />
    <rect className="solid" x="113" y="8" width="34" height="62" rx="17" /><circle className="stop" cx="130" cy="26" r="9" /><circle className="dim" cx="130" cy="50" r="9" /></>,
  /** The same signal, showing clear. */
  clear: <><path className="rail" d="M0 104h240M0 116h240" /><path className="tie" d="M20 100v20M56 100v20M92 100v20M164 100v20M200 100v20" /><path className="strong" d="M130 120V66" />
    <rect className="solid" x="113" y="8" width="34" height="62" rx="17" /><circle className="dim" cx="130" cy="26" r="9" /><circle className="go" cx="130" cy="50" r="9" /></>,
  /** A ticket that was torn. */
  ticket: <><path className="rail" d="M0 104h240M0 116h240" /><path className="paper" d="M52 24h62l-8 11 10 11-10 11 8 11H52z" /><path className="paper" d="M128 32h62v44h-64l8-11-10-11 10-11z" transform="rotate(6 158 54)" />
    <path className="accent" d="M62 34h26v6H62zM62 48h18v6H62z" /></>,
  /** A seat nobody has taken. */
  seat: <><path className="rail" d="M0 104h240M0 116h240" /><rect className="accent" x="92" y="14" width="18" height="60" rx="8" transform="rotate(-8 101 44)" /><rect className="accent" x="98" y="62" width="54" height="16" rx="8" />
    <path className="strong" d="M124 78v26M106 104h36M112 48h34" /></>,
};
export const Art = ({ kind }: { kind: keyof typeof pictures }) => <svg className="art" viewBox="0 0 240 124" aria-hidden="true">{pictures[kind]}</svg>;

/** A whole page that says one thing: what happened, and what to do next. */
export function Status({ art, page, title, children }: { art: keyof typeof pictures; page: string; title: string; children: ReactNode }) {
  return <div className="page status"><Art kind={art} /><PageTitle page={page}>{title}</PageTitle>{children}</div>;
}

export function NotFound() {
  return <Status art="end" page="Page not found" title="This page does not exist">
    <p>The line ends here. The address may be mistyped, or the page may have moved.</p>
    <div className="actions"><button type="button" className="primary" onClick={() => go("/search")}>Find a train</button>
      <button type="button" onClick={() => go("/trips")}>View my trips</button></div></Status>;
}

/** Shown when the site itself could not load its first data. */
export function SiteDown({ message, retry }: { message: string; retry: () => void }) {
  return <Status art="signal" page="Not available" title="Railpass is not answering"><div role="alert"><p>{message}</p></div>
    <p>Bookings and tickets you already have are safe.</p>
    <button type="button" className="primary" onClick={retry}>Try again</button></Status>;
}

/** Keeps one broken page from taking the whole site with it. */
export class Guard extends Component<{ children: ReactNode }, { broken: boolean }> {
  override state = { broken: false };
  static getDerivedStateFromError() { return { broken: true }; }
  override render() {
    return this.state.broken ? <Status art="signal" page="Something went wrong" title="This page stopped working">
      <p>Load it again. If you were booking or paying, check My trips first, because it may have gone through.</p>
      <div className="actions"><button type="button" className="primary" onClick={() => location.reload()}>Load again</button>
        <button type="button" onClick={() => location.assign("/trips")}>View my trips</button></div></Status> : this.props.children;
  }
}

const bone = (name: string, key?: number) => <i key={key} className={name} />;
const shapes = {
  trains: <>{[0, 1, 2].map(i => <div key={i} className="bone-row"><div>{bone("w60 tall")}{bone("w30")}</div><div>{bone("tall")}{bone("thin")}</div><div>{bone("w60 tall")}{bone("key")}</div></div>)}</>,
  trips: <>{[0, 1, 2].map(i => <div key={i} className="bone-card"><div>{bone("w60 tall")}{bone("w40")}{bone("w30")}</div>{bone("pill")}</div>)}</>,
  ticket: <div className="bone-ticket"><div className="bone-head">{bone("w40 tall")}{bone("w30 tall")}</div>{bone("w60 tall")}{bone("w40")}{bone("w60 tall")}{bone("w40")}{bone("")}{bone("")}{bone("w60")}</div>,
  lines: <div className="bone-ticket">{bone("w40 tall")}{bone("")}{bone("")}{bone("w60")}</div>,
};
/** The outline of what is coming, so nothing moves when it arrives. */
export const Bones = ({ kind }: { kind: keyof typeof shapes }) => <><div className={`bones ${kind}`} aria-hidden="true">{shapes[kind]}</div>{kind !== "trains" && <p className="visually-hidden" role="status">Loading</p>}</>;
