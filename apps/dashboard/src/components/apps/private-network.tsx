import { Pencil, Trash2 } from "lucide-react";
import { useCallback, useEffect, useId, useState } from "react";
import { appsApi, type PrivateNetwork } from "@/lib/apps-api";
import { ApiError } from "@/lib/roll-api";
import { Field, Segmented } from "../redis/shared";
import { btn, Confirm, Connecting, ErrorNote, input, Panel, primary } from "../ui";
import { message, type Runner } from "./shared";

type Kind = PrivateNetwork["kind"];
type Route = PrivateNetwork["routes"][number];

/** Routes an environment's private network has at most (the API's `MAX_ROUTES`). */
const MAX_ROUTES = 20;

const KIND_NAME: Record<Kind, string> = { wireguard: "WireGuard", tailscale: "Tailscale" };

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

/** What's typed could still become a reference (`ro`, `roll://prod…`): anything else is a value, and isn't kept. */
const couldBeReference = (v: string) => (v.length < 7 ? "roll://".startsWith(v) : v.startsWith("roll://"));

/** A Tailscale control server as `tailscale up --login-server` takes it: an http(s) URL, one line. */
const loginServerOk = (u: string) => u.length <= 200 && /^https?:\/\/[^/]/.test(u) && /^[\x21-\x7e]+$/.test(u) && !/["'\\`$;&|]/.test(u);

function Status({ status }: { status: string }) {
  const failed = status.startsWith("failed");
  return (
    <span className={`inline-flex min-w-0 items-center gap-1.5 text-[12px] ${failed ? "text-danger" : status === "running" ? "text-fg" : "text-muted"}`}>
      <i className={`size-1.5 shrink-0 rounded-full ${failed ? "bg-danger" : status === "running" ? "bg-ok" : "bg-subtle"}`} />
      <span className="truncate" title={status}>
        {status}
      </span>
    </span>
  );
}

/**
 * An environment's private network into the customer's own (`roll apps private-network`): a
 * WireGuard peer or a Tailscale node, and the names the app reaches through it. Only the
 * `roll://` reference to its config is ever here; the config stays in roll secrets.
 */
export function PrivateNetworkPanel({ service, env, changed, runner }: { service: string; env: string; /** Moves when the environment does (a deploy, its state): the peer's status is read again. */ changed?: string; runner: Runner }) {
  const fixId = useId();
  // undefined: not read yet; null: none set.
  const [net, setNet] = useState<PrivateNetwork | null | undefined>(undefined);
  const [failed, setFailed] = useState<string | null>(null);
  const [editing, setEditing] = useState(false);
  const [removing, setRemoving] = useState(false);
  const [kind, setKind] = useState<Kind>("wireguard");
  const [secret, setSecret] = useState("");
  // A value (a config, a key) was typed or pasted where its reference goes: dropped, and said.
  const [dropped, setDropped] = useState(false);
  const [loginServer, setLoginServer] = useState("");
  const [routeText, setRouteText] = useState("");

  const load = useCallback(
    () =>
      appsApi.privateNetwork(service, env).then(
        (n) => {
          setNet(n);
          setFailed(null);
        },
        (e: unknown) => {
          if (e instanceof ApiError && e.status === 404) {
            setNet(null);
            setFailed(null);
          } else setFailed(message(e));
        },
      ),
    [service, env],
  );
  useEffect(() => {
    void load();
  }, [load, changed]);

  const open = () => {
    setKind(net?.kind ?? "wireguard");
    setSecret(net?.secret ?? "");
    setLoginServer(net?.login_server ?? "");
    setRouteText((net?.routes ?? []).map((r) => `${r.name}=${r.target}`).join("\n"));
    setDropped(false);
    setRemoving(false);
    setEditing(true);
  };
  const typeSecret = (v: string) => {
    const reference = couldBeReference(v);
    setSecret(reference ? v : "");
    setDropped(!reference);
  };

  const parsed = parseRoutes(routeText, kind);
  const secretWrong = secretProblem(secret.trim(), env);
  const loginWrong = kind === "tailscale" && loginServer.trim() !== "" && !loginServerOk(loginServer.trim());
  const ok = secret.trim() !== "" && !secretWrong && !loginWrong && parsed.problems.length === 0 && parsed.routes.length > 0;

  const save = () =>
    runner.run("private-network", async () => {
      const saved = await appsApi.setPrivateNetwork(service, env, {
        secret: secret.trim(),
        routes: parsed.routes,
        kind,
        ...(kind === "tailscale" && loginServer.trim() ? { login_server: loginServer.trim() } : {}),
      });
      setNet(saved);
      setEditing(false);
    });

  return (
    <Panel title="Private network" aside={net && !editing ? <Status status={net.status} /> : undefined}>
      <div className="space-y-4 p-5">
        <p className="text-[13px] text-muted">
          <span className="font-mono text-fg">{env}</span>'s way into your own network: a WireGuard peer or a Tailscale node, and the names its code reaches through it. The tunnel's config stays in roll
          secrets; only its reference is kept here, read as whoever sets it. Setting or removing it takes an admin.
        </p>
        {failed && <ErrorNote error={`Its private network couldn't be read: ${failed}`} />}
        {net === undefined && !failed && <Connecting shape="lines" rows={2} label="Loading the private network…" />}

        {net && !editing && (
          <>
            <dl className="grid gap-x-6 gap-y-3 text-[12.5px] sm:grid-cols-[auto_minmax(0,1fr)]">
              <dt className="text-subtle">Tunnel</dt>
              <dd>{KIND_NAME[net.kind]}</dd>
              <dt className="text-subtle">{net.kind === "tailscale" ? "Auth key" : "Config"}</dt>
              <dd className="truncate font-mono text-[12px]" title="The reference, never what it reads">
                {net.secret}
              </dd>
              {net.login_server && (
                <>
                  <dt className="text-subtle">Control server</dt>
                  <dd className="truncate font-mono text-[12px]">{net.login_server}</dd>
                </>
              )}
            </dl>
            <ul className="divide-y divide-line rounded-lg border border-line" aria-label="Routes">
              {net.routes.map((r) => (
                <li key={r.name} className="flex flex-wrap items-center gap-x-3 gap-y-0.5 px-3 py-2 font-mono text-[12px]">
                  <span title={r.name} className="min-w-0 truncate">{r.name}</span>
                  <span className="text-subtle">→</span>
                  <span className="min-w-0 truncate text-muted">{r.target}</span>
                </li>
              ))}
            </ul>
          </>
        )}

        {net === null && !editing && (
          <div className="flex flex-wrap items-center justify-between gap-3">
            <p className="text-[13px] text-muted">None set: its code reaches the project's network and the internet as usual.</p>
            <button type="button" className={btn} onClick={open}>
              Set it up
            </button>
          </div>
        )}

        {editing && (
          <form
            className="rise space-y-4"
            onSubmit={(e) => {
              e.preventDefault();
              if (ok) void save();
            }}
          >
            <div className="grid gap-x-3 gap-y-4 sm:grid-cols-2">
              <Field label="Tunnel">
                <Segmented
                  value={kind}
                  options={[
                    { label: "wireguard", value: "wireguard" },
                    { label: "tailscale", value: "tailscale" },
                  ]}
                  onChange={setKind}
                />
              </Field>
              <Field label={kind === "tailscale" ? "Auth key, as a reference" : "WireGuard config, as a reference"}>
                <input
                  value={secret}
                  onChange={(e) => typeSecret(e.target.value)}
                  placeholder={`roll://${env}/${kind === "tailscale" ? "TS_KEY" : "WG"}`}
                  spellCheck={false}
                  autoComplete="off"
                  aria-invalid={!!secretWrong || dropped}
                  aria-describedby={[dropped && `${fixId}-dropped`, secretWrong && `${fixId}-secret`].filter(Boolean).join(" ") || undefined}
                  className={`${input} w-full font-mono text-[12px] ${secretWrong || dropped ? "border-danger/60" : ""}`}
                />
              </Field>
              {kind === "tailscale" && (
                <Field label="Control server" hint="only when it isn't Tailscale's (Headscale)">
                  <input
                    value={loginServer}
                    onChange={(e) => setLoginServer(e.target.value)}
                    placeholder="https://headscale.acme.corp"
                    spellCheck={false}
                    aria-invalid={loginWrong}
                    aria-describedby={loginWrong ? `${fixId}-login` : undefined}
                    className={`${input} w-full font-mono text-[12px] ${loginWrong ? "border-danger/60" : ""}`}
                  />
                </Field>
              )}
            </div>
            <Field label="Routes, NAME=HOST:PORT a line">
              <textarea
                value={routeText}
                onChange={(e) => setRouteText(e.target.value)}
                rows={3}
                placeholder={kind === "tailscale" ? "api.acme.corp=api.tail1234.ts.net:443" : "db.acme.corp=10.0.3.4:5432"}
                spellCheck={false}
                aria-invalid={parsed.problems.length > 0}
                aria-describedby={parsed.problems.map((_, n) => `${fixId}-route-${n}`).join(" ") || undefined}
                className={`${input} w-full resize-y py-1.5 font-mono text-[12px] ${parsed.problems.length ? "border-danger/60" : ""}`}
              />
            </Field>
            {(dropped || secretWrong || loginWrong || parsed.problems.length > 0) && (
              <ul className="space-y-0.5 text-[12px] text-danger" aria-label="What to fix">
                {dropped && (
                  <li id={`${fixId}-dropped`}>
                    That isn't a reference, so it wasn't kept: put the {kind === "tailscale" ? "auth key" : "config"} in roll secrets and name it here (roll://{env}/KEY), never the value itself.
                  </li>
                )}
                {secretWrong && <li id={`${fixId}-secret`}>{secretWrong}</li>}
                {loginWrong && <li id={`${fixId}-login`}>The control server is an http(s) URL, one line.</li>}
                {parsed.problems.map((p, n) => (
                  <li key={p} id={`${fixId}-route-${n}`}>{p}</li>
                ))}
              </ul>
            )}
            <p className="text-[12px] text-subtle">
              {kind === "tailscale"
                ? "The key must be reusable and ephemeral: each start is a new node, gone from the tailnet when it stops."
                : "Each name answers on the project's network; its target is an address inside the config's AllowedIPs."}
            </p>
            <div className="flex gap-2">
              <button type="submit" className={primary} disabled={!ok || runner.busy !== null}>
                {runner.busy === "private-network" ? <span className="shimmer">Saving…</span> : "Save"}
              </button>
              <button type="button" className={btn} onClick={() => setEditing(false)}>
                Cancel
              </button>
            </div>
          </form>
        )}

        {net && !editing && !removing && (
          <div className="flex gap-2">
            <button type="button" className={btn} disabled={runner.busy !== null} onClick={open}>
              <Pencil className="size-3.5" /> Edit
            </button>
            <button type="button" className={btn} disabled={runner.busy !== null} onClick={() => setRemoving(true)}>
              <Trash2 className="size-3.5" /> Remove
            </button>
          </div>
        )}
        {net && removing && (
          <Confirm
            word={env}
            action="Remove the private network"
            busy={runner.busy === "private-network"}
            onCancel={() => setRemoving(false)}
            onConfirm={() =>
              void runner.run("private-network", async () => {
                await appsApi.deletePrivateNetwork(service, env);
                setNet(null);
                setRemoving(false);
              })
            }
          >
            Its peer and forwarders stop now: <span className="font-mono text-fg">{env}</span>'s code no longer reaches {net.routes.map((r) => r.name).join(", ")}. The secret in roll secrets stays.
          </Confirm>
        )}
      </div>
    </Panel>
  );
}
