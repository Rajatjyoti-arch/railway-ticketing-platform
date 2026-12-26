import type { ButtonHTMLAttributes, ReactNode } from "react";

/** The button itself becomes the progress line, in the same space, so nothing around it moves. */
export function ProgressButton({ busy, note, children, ...rest }: ButtonHTMLAttributes<HTMLButtonElement> & { busy: boolean; note: string; children: ReactNode }) {
  return <span className="to-progress" data-busy={busy || undefined}>
    <button className="primary" {...rest} disabled={busy || rest.disabled}><span>{children}</span></button>
    <span className="to-progress-note" aria-hidden="true">{busy && note}</span>
  </span>;
}
