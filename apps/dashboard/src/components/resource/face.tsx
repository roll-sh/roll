import type { ReactNode } from "react";
import { logos, type Logo } from "@/lib/logos";
import type { CardKind } from "./page";

/** Each kind's own colour, quiet: its card's ground, edge and drawing, and its page's charts (`--kind`; `--kind-*`, globals.css). */
export const colourOf = (kind: CardKind) => `var(--kind-${kind})`;

// roll's own marks, for the kinds that have no logo everyone knows: solid shapes on the logos'
// 24 px grid, so they weigh the same beside them.
const own: Partial<Record<CardKind, ReactNode>> = {
  bucket: (
    <>
      <path d="M1.6 5.2C1.6 3 6.3 1.6 12 1.6S22.4 3 22.4 5.2 17.7 8.8 12 8.8 1.6 7.4 1.6 5.2Z" />
      <path d="M1.9 8.3C4.1 10 7.9 10.8 12 10.8s7.9-.8 10.1-2.5l-2.3 11.6c-.3 1.6-3.8 2.7-7.8 2.7s-7.5-1.1-7.8-2.7Z" />
    </>
  ),
  queue: (
    <>
      <rect x="0.8" y="6.5" width="6" height="11" rx="1.8" />
      <rect x="8.3" y="6.5" width="6" height="11" rx="1.8" />
      <path d="M16.2 4.8c0-1.2 1.4-1.8 2.2-.9l5.2 7c.5.7.5 1.5 0 2.2l-5.2 7c-.8.9-2.2.3-2.2-.9Z" />
    </>
  ),
  stream: (
    <g fill="none" stroke="currentColor" strokeWidth="3.4" strokeLinecap="round">
      <path d="M2.2 5.8c3.3-3.4 6.5-3.4 9.8 0s6.5 3.4 9.8 0" />
      <path d="M2.2 12.2c3.3-3.4 6.5-3.4 9.8 0s6.5 3.4 9.8 0" />
      <path d="M2.2 18.6c3.3-3.4 6.5-3.4 9.8 0s6.5 3.4 9.8 0" />
    </g>
  ),
  search: (
    <g fill="none" stroke="currentColor" strokeLinecap="round">
      <circle cx="10" cy="10" r="7.3" strokeWidth="3.6" />
      <path d="M16 16l5.6 5.6" strokeWidth="4.2" />
    </g>
  ),
  nosql: (
    <>
      {Array.from({ length: 6 }, (_, i) => (
        <circle key={i} cx={(12 + 8.7 * Math.sin((i * Math.PI) / 3)).toFixed(2)} cy={(12 - 8.7 * Math.cos((i * Math.PI) / 3)).toFixed(2)} r="3.1" />
      ))}
      <circle cx="12" cy="12" r="2.6" />
    </>
  ),
  secrets: (
    <>
      <path fillRule="evenodd" d="M8 9.1a6.9 6.9 0 1 0 0 13.8A6.9 6.9 0 0 0 8 9.1Zm-1.5 6.2a2.2 2.2 0 1 1 0 4.4 2.2 2.2 0 0 1 0-4.4Z" />
      <path d="M11.4 12.6 20.8 3.2M15.6 8.4l3.7 3.7M19.2 4.8l2.6 2.6" fill="none" stroke="currentColor" strokeWidth="3.4" strokeLinecap="round" />
    </>
  ),
  tasks: <path fillRule="evenodd" d="M12 1.4a10.6 10.6 0 1 0 0 21.2 10.6 10.6 0 0 0 0-21.2Zm1.6 5.4v4.5l3.3 1.9a1.6 1.6 0 0 1-1.6 2.8l-4.1-2.4a1.6 1.6 0 0 1-.8-1.4V6.8a1.6 1.6 0 0 1 3.2 0Z" />,
  repo: (
    <>
      <path d="M6 6v12M18 7.5v.7c0 3.2-1.8 4.6-5 4.9-3.9.4-7 1.3-7 4.9" fill="none" stroke="currentColor" strokeWidth="3" strokeLinecap="round" />
      <circle cx="6" cy="5" r="3.7" />
      <circle cx="6" cy="19" r="3.7" />
      <circle cx="18" cy="5" r="3.7" />
    </>
  ),
  mcp_upstream: (
    <>
      <rect x="5.6" y="1.2" width="3.6" height="8" rx="1.8" />
      <rect x="14.8" y="1.2" width="3.6" height="8" rx="1.8" />
      <path d="M4.2 7.6h15.6c1 0 1.8.8 1.8 1.8v1.2a9.6 9.6 0 0 1-7.8 9.4v1a1.8 1.8 0 0 1-3.6 0v-1a9.6 9.6 0 0 1-7.8-9.4V9.4c0-1 .8-1.8 1.8-1.8Z" />
    </>
  ),
  // A run that passed.
  ci: <path fillRule="evenodd" d="M12 1.4a10.6 10.6 0 1 0 0 21.2 10.6 10.6 0 0 0 0-21.2ZM9.2 8c0-1.2 1.3-2 2.4-1.4l6 3.9c1 .7 1 2.2 0 2.9l-6 3.9c-1.1.7-2.4 0-2.4-1.3Z" />,
  service: <path d="M4 1.5h16A2.5 2.5 0 0 1 22.5 4v5a2 2 0 0 1-2 2h-17a2 2 0 0 1-2-2V4A2.5 2.5 0 0 1 4 1.5ZM3.5 13h17a2 2 0 0 1 2 2v5a2.5 2.5 0 0 1-2.5 2.5H4A2.5 2.5 0 0 1 1.5 20v-5a2 2 0 0 1 2-2Z" />,
};

/**
 * What a kind looks like wherever it's named: the logo of what runs there (`logo`, an app's own), or roll's
 * mark for the kind, in its own colour. The same on a card, on its page's top row and in a list.
 */
export function Face({ kind, logo, size = 32 }: { kind: CardKind; logo?: Logo; size?: number }) {
  const known = logo ?? (kind === "postgres" || kind === "redis" || kind === "sqlite" || kind === "mysql" ? kind : undefined);
  if (known) {
    const of = logos[known];
    const { d, color, title } = of;
    return (
      <svg className="block shrink-0" viewBox="0 0 24 24" width={size} height={size} fill={color ?? "var(--fg)"} role="img" aria-label={title}>
        {"lines" in of && <path d={d.slice(0, d.indexOf("z") + 1)} />}
        <path d={d} fill={"lines" in of ? of.lines : undefined} />
      </svg>
    );
  }
  return (
    <svg className="block shrink-0" style={{ color: `var(--kind-${kind}-mark)` }} viewBox="0 0 24 24" width={size} height={size} fill="currentColor" aria-hidden="true">
      {own[kind]}
    </svg>
  );
}
