import { type PrivateNetwork } from "@/lib/apps-api";

type Kind = PrivateNetwork["kind"];
type Route = PrivateNetwork["routes"][number];

/** Routes an environment's private network has at most (the API's `MAX_ROUTES`). */
const MAX_ROUTES = 20;

/** An IPv4 address's bytes (no leading zeros, as the API reads them). */
function ipv4(host: string): number[] | null {
  const parts = host.split(".");
  if (parts.length !== 4 || !parts.every((p) => /^(0|[1-9]\d{0,2})$/.test(p) && Number(p) <= 255)) return null;
  return parts.map(Number);
}

/** An IPv6 address's eight groups (`::` filled in, a dotted quad at its end read as two). */
function ipv6(host: string): number[] | null {
  if (!host.includes(":") || !/^[0-9a-fA-F:.]+$/.test(host)) return null;
  const halves = host.split("::");
  if (halves.length > 2) return null;
  const groups = (half: string): number[] | null => {
    if (!half) return [];
    const out: number[] = [];
    const words = half.split(":");
    for (const [i, w] of words.entries()) {
      if (w.includes(".")) {
        const v4 = i === words.length - 1 ? ipv4(w) : null;
        if (!v4) return null;
        out.push((v4[0] << 8) | v4[1], (v4[2] << 8) | v4[3]);
      } else if (/^[0-9a-fA-F]{1,4}$/.test(w)) out.push(parseInt(w, 16));
      else return null;
    }
    return out;
  };
  const head = groups(halves[0]);
  const tail = halves.length === 2 ? groups(halves[1]) : [];
  if (!head || !tail) return null;
  if (halves.length === 1) return head.length === 8 ? head : null;
  const gap = 8 - head.length - tail.length;
  return gap >= 1 ? [...head, ...Array<number>(gap).fill(0), ...tail] : null;
}

/** A DNS name with a dot (`db.acme.corp`): what a route answers to, so it never shadows a service. */
const dnsName = (n: string) => n.length <= 253 && n.includes(".") && n.split(".").every((l) => /^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$/i.test(l));

/**
 * Routes as `roll apps private-network --route` takes them, `NAME=HOST:PORT` a line, checked as
 * the API checks them (`apps-control/src/peering.rs`): what it would refuse is said here, by line.
 */
export function parseRoutes(text: string, kind: Kind): { routes: Route[]; problems: string[] } {
  const routes: Route[] = [];
  const problems: string[] = [];
  const ports = new Set<number>();
  for (const raw of text.split("\n")) {
    const line = raw.trim();
    if (!line) continue;
    const eq = line.indexOf("=");
    if (eq < 1) {
      problems.push(`${line}: a route is NAME=HOST:PORT`);
      continue;
    }
    const name = line.slice(0, eq).trim().toLowerCase();
    const target = line.slice(eq + 1).trim();
    if (!dnsName(name)) {
      problems.push(`${name}: a name is a DNS name with a dot in it (db.acme.corp)`);
      continue;
    }
    if (name.endsWith(".internal")) {
      problems.push(`${name}: .internal is the project's services' own; name it otherwise (db.acme.corp)`);
      continue;
    }
    const colon = target.lastIndexOf(":");
    const port = colon > 0 && /^\d{1,5}$/.test(target.slice(colon + 1)) ? Number(target.slice(colon + 1)) : 0;
    const host = colon > 0 ? target.slice(0, colon).replace(/^\[/, "").replace(/\]$/, "") : "";
    if (!host || port < 1 || port > 65535) {
      problems.push(`${target || name}: a target is host:port, the port 1–65535`);
      continue;
    }
    const v4 = ipv4(host);
    const v6 = v4 ? null : ipv6(host);
    if (!v4 && !v6 && !(dnsName(host) || /^[a-z0-9-]+$/i.test(host))) {
      problems.push(`${target}: the host is an address or a name`);
      continue;
    }
    const unreachable = v4
      ? v4[0] === 127 || v4.every((b) => b === 0) || v4.every((b) => b === 255) || (v4[0] >= 224 && v4[0] <= 239) || (v4[0] === 169 && v4[1] === 254)
      : v6
        ? v6.every((g) => g === 0) || (v6.slice(0, 7).every((g) => g === 0) && v6[7] === 1) || v6[0] >> 8 === 0xff || (v6[0] & 0xffc0) === 0xfe80
        : false;
    if (unreachable) {
      problems.push(`${target}: not a loopback, link-local or broadcast address`);
      continue;
    }
    if (kind === "wireguard" && !v4 && !v6) {
      problems.push(`${target}: a WireGuard route goes to an address inside the tunnel (its AllowedIPs), not a name`);
      continue;
    }
    if (kind === "tailscale") {
      const tailnet = v4 ? v4[0] === 100 && (v4[1] & 0xc0) === 64 : v6 ? v6[0] === 0xfd7a && v6[1] === 0x115c && v6[2] === 0xa1e0 : host.endsWith(".ts.net");
      if (!tailnet) {
        problems.push(`${target}: a Tailscale route goes to a tailnet address (100.64.0.0/10, fd7a:115c:a1e0::/48) or a MagicDNS name (….ts.net)`);
        continue;
      }
      if (port === 1055) {
        problems.push(`${target}: port 1055 is the node's own`);
        continue;
      }
    }
    if (routes.some((r) => r.name === name)) {
      problems.push(`${name} is named twice`);
      continue;
    }
    if (ports.has(port)) {
      problems.push(`two routes go to port ${port}: each route's port is its own`);
      continue;
    }
    ports.add(port);
    routes.push({ name, target: `${v6 ? `[${host}]` : host}:${port}` });
  }
  if (routes.length > MAX_ROUTES) problems.push(`at most ${MAX_ROUTES} routes`);
  return { routes, problems };
}

/** Why the reference isn't one the API takes (null: it is). The value itself never goes here. */
export function secretProblem(secret: string, env: string): string | null {
  if (!secret) return null;
  if (!secret.startsWith("roll://") || /\s/.test(secret) || secret.length > 512) return "A roll:// reference to the secret in roll secrets, one word: roll://ENV/KEY.";
  if (!secret.startsWith(`roll://${env}/`) || secret.endsWith("/") || secret.includes("@")) return `A private network reads its own environment's secret: roll://${env}/KEY`;
  return null;
}
