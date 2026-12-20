/**
 * A person's own connections (docs/mcp.md, "A person's own connections"): their Linear, their
 * Notion, any MCP server that takes their own sign-in, connected from a bot's card in their own
 * chat or listed in their profile. Theirs alone: their own bots use it as them, nobody else sees it.
 * Small, and apart from `mcp-gateway-api.ts`, so the chat carries it without the MCP pages.
 */

import { call } from "./roll-api";

/** One of their connections (`GET /v1/mcp/me/connections`). Never a token. */
export interface MyConnection {
  upstream: string;
  name: string;
  /** The server's origin (`https://mcp.linear.app`). */
  origin: string;
  /** Their own (set up for them alone), or the deployment's that they signed in to. */
  personal: boolean;
  connection: { state: "connected" | "step_up" | "reconnect"; connected_at: number; scopes: string | null } | null;
  /** The tools it offers them. */
  tools: number;
}

/** What starting one answers: where their browser goes, or `connected` when it already is. */
export interface ConnectStarted {
  upstream: string;
  name: string;
  personal: boolean;
  connected: boolean;
  authorize_url?: string;
}

export const myConnectionsApi = {
  list: () => call<MyConnection[]>("GET", "/v1/mcp/me/connections"),
  /** Start their sign-in: a service roll knows (`linear`) or an MCP server's URL, landing back on `return_to`. */
  start: (to: { service?: string | null; url?: string | null; name?: string | null }, returnTo: string) =>
    call<ConnectStarted>("POST", "/v1/mcp/me/connections", { ...(to.service ? { service: to.service } : { url: to.url, name: to.name }), return_to: returnTo }),
  /** End it; one of their own goes with it. */
  disconnect: (upstream: string) => call<void>("DELETE", `/v1/mcp/upstreams/${encodeURIComponent(upstream)}/connection`),
};

/** The browser leaves for a service's sign-in page (a seam: tests stand in for it). */
export const leave = {
  to: (url: string) => window.location.assign(url),
};

/**
 * The authorization server's page to send the person's browser to, when it's one to follow: the
 * server's choice, so only a web address is followed (never `javascript:` or another scheme).
 */
export function authorizeHref(url: string): string | null {
  try {
    const u = new URL(url);
    return u.protocol === "https:" || u.protocol === "http:" ? u.href : null;
  } catch {
    return null;
  }
}

export const CONNECT_OUTCOMES = ["connected", "denied", "failed", "expired", "mismatch"] as const;
export type ConnectOutcome = (typeof CONNECT_OUTCOMES)[number];

/**
 * How a sign-in went, as its callback told the page (`?mcp_connect=…&mcp_upstream=<name>`). A
 * link can be written by anyone, so the outcome is one of roll's five and the name is shaped like
 * an upstream's; anything else isn't a landing.
 */
export function connectLanding(search: string): { outcome: ConnectOutcome; upstream: string | null } | null {
  const q = new URLSearchParams(search);
  const outcome = q.get("mcp_connect") as ConnectOutcome | null;
  if (!outcome || !CONNECT_OUTCOMES.includes(outcome)) return null;
  const name = q.get("mcp_upstream");
  return { outcome, upstream: name && /^[a-z0-9-]{1,32}$/.test(name) ? name : null };
}

/** The page's query without a landing's two keys (everything else is kept as written). */
export function withoutLanding(search: string): string {
  const q = new URLSearchParams(search);
  q.delete("mcp_connect");
  q.delete("mcp_upstream");
  const rest = q.toString();
  return rest ? `?${rest}` : "";
}
