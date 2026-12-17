import type { KeyLimits } from "./agents-api";

/** Where `roll connect` asks for a gateway when it isn't told: roll's own. */
const DEFAULT_GATEWAY = "https://gateway.roll.sh";

/** `https://acme-x7k2.gateway.roll.sh` → `https://gateway.roll.sh`, the domain `roll connect` asks. */
export function gatewayDomain(url: string): string {
  try {
    const u = new URL(url);
    return `${u.protocol}//${u.host.split(".").slice(1).join(".")}`;
  } catch {
    return DEFAULT_GATEWAY;
  }
}

/** The command that sets up a computer. It asks for the key (never an argument: that would put
 *  the key in the shell's history and the process list). */
export function connectCommand(url: string): string {
  const domain = gatewayDomain(url);
  return ["roll connect", ...(domain === DEFAULT_GATEWAY ? [] : [`--gateway ${domain}`])].join(" ");
}

/** The fragment stays out of page requests, link previews, referrers and access logs. */
export function guestLink(origin: string, owner: string, token: string): string {
  return `${origin}/agents/connect/${encodeURIComponent(owner)}#${token}`;
}

export type GuestKey = { key: string; url: string; limits: KeyLimits };
export type ClaimResult = { status: "claimed"; access: GuestKey } | { status: "gone" | "retry" | "unreadable" };

/** No dashboard session, no operator headers. Prepare the browser key and decoder before spending the link. */
export async function claimGatewayKey(owner: string, token: string): Promise<ClaimResult> {
  const [{ gatewayClaimD, PUBLIC_KEY_CONTEXT }, { oneTimeKey }, { decode }, { apiUrl }] = await Promise.all([
    import("./agents-api"),
    import("./agents-seal"),
    import("./decode"),
    import("./roll-api"),
  ]);
  const one = await oneTimeKey();
  const response = await fetch(apiUrl(`/v1/code/agents/${encodeURIComponent(owner)}/gateway/links/claim`), {
    method: "POST",
    credentials: "omit",
    cache: "no-store",
    redirect: "error",
    referrerPolicy: "no-referrer",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ token, seal_key: one.public }),
  });
  if (!response.ok) return { status: response.status === 404 || response.status === 410 ? "gone" : "retry" };
  try {
    const { url, limits, sealed } = decode(gatewayClaimD, await response.json());
    const key = await one.open(PUBLIC_KEY_CONTEXT, sealed);
    // Only offer to copy a gateway key, never arbitrary text from a gateway host.
    if (!/^rgk_[a-z2-7]{58}$/.test(key)) return { status: "unreadable" };
    return { status: "claimed", access: { url, key, limits } };
  } catch {
    return { status: "unreadable" };
  }
}
