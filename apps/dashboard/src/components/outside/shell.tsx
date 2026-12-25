import type { ReactNode } from "react";
import { type MarkState, RollLogo } from "@roll/brand";
import "./outside.css";

/** What somebody without an account sees: the logo, and one thing in the middle. */
export function Outside({ state = "idle", children }: { state?: MarkState; children: ReactNode }) {
  return (
    <div className="ou-page">
      <header>
        <a href="/" aria-label="roll home">
          <RollLogo state={state} size={20} />
        </a>
      </header>
      <main id="main">{children}</main>
    </div>
  );
}

/** Nothing to do here, and why. */
export function Ended({ title, children }: { title: string; children: ReactNode }) {
  return (
    <Outside>
      <h1>{title}</h1>
      <p>{children}</p>
    </Outside>
  );
}

/** What whoever sent the link wrote. Their words, not roll's, so it says whose. */
export function Note({ by, children }: { by: string; children: string }) {
  return (
    <figure>
      <figcaption>{by} wrote</figcaption>
      <blockquote>{children}</blockquote>
    </figure>
  );
}

/** "23 more hours". The server's clock says it first, so nothing jumps, and a time zone never matters. */
export function moreTime(until: number, now: number) {
  const s = Math.max(0, until - now) / 1000;
  const [n, unit] = s < 3570 ? [Math.max(1, Math.round(s / 60)), "minute"] : s < 84_600 ? [Math.round(s / 3600), "hour"] : [Math.round(s / 86_400), "day"];
  return `${n} more ${unit}${n === 1 ? "" : "s"}`;
}
