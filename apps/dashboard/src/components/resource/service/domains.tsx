import { useCallback, useEffect, useRef, useState } from "react";
import { ArrowUpRight, Ellipsis, Pencil, Plus, RefreshCw, Trash2 } from "lucide-react";
import { Menu, MenuItem, MenuPopup, MenuTrigger } from "@/components/agents/ui/menu";
import { confirmAction } from "@/components/confirm-dialog";
import { appsApi, refused, type DnsAt, type DnsProvider, type Domain } from "@/lib/apps-api";
import { noticeFailed, showNotice } from "@/lib/notice";
import { toDo as asking } from "@/lib/reauth";
import { secretsApi } from "@/lib/secrets-api";
import { rollRef } from "@/lib/secrets-ref";
import { PlaceTools } from "../named";
import { AskAdmins } from "../people";
import { Choice, Folded, Pick, TextField } from "../settings";
import { Button, Heard, Say } from "../states";
import { Fact } from "../values";
import type { Env } from "./data";
import type { Desk } from "./desk";
import { CopyIt, Records } from "./dns-records";
import { isTop, pairOf, recordsOf, toDo, waitsFor, zoneOf, type DnsRecord } from "./domain-records";
import { listed } from "./model";
import { Environments, useNow } from "./parts";
import { envName, sentence, span } from "./words";

const NAME = /^(?=.{1,253}$)(\*\.)?([a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?\.)+[a-z]{2,63}$/;
const OWN = /^(?!.*--)[a-z0-9][a-z0-9-]{1,54}[a-z0-9]$/;
/** One nobody proved is taken off after this (`PENDING_CLAIM_TTL`), so its real owner can have it. */
const KEPT = 7 * 86_400_000;
const LOOK = 15_000;

/** Found, but not answering yet, or not found: either way roll goes on by itself. */
const waits = (d: Domain) => d.kind === "custom" && (d.status !== "active" || d.tls === "pending");

export function Domains({ desk }: { desk: Desk }) {
  const { app } = desk;
  return (
    <div className="ap-page ap-domains">
      <PlaceTools of={<Environments desk={desk} />} />
      <Heard of={app.env} what="its domains">
        {(env) => <List key={env.name} desk={desk} env={env} />}
      </Heard>
    </div>
  );
}

/** Asks DNS again and again while somebody looks and one of them waits. The server does it every minute too, whoever looks. */
function useLooking(desk: Desk, env: Env) {
  const { id, name, show } = desk.app;
  const [last, setLast] = useState<{ at: number; failed: boolean }>();
  const [busy, setBusy] = useState(false);
  const all = useRef(env.domains);
  all.current = env.domains;
  const look = useCallback(async () => {
    setBusy(true);
    const heard = await Promise.all(all.current.filter(waits).map((d) => appsApi.verifyDomain(id, name, d.hostname).catch(() => undefined)));
    setBusy(false);
    setLast({ at: Date.now(), failed: !heard.some(Boolean) });
    for (const now of heard) if (now?.status === "active" && all.current.find((d) => d.hostname === now.hostname)?.status !== "active") showNotice({ text: `${now.hostname} was found${now.tls === "pending" ? ". Its certificate takes a minute or two" : " and works"}` });
    show({ domains: all.current.map((d) => heard.find((h) => h?.hostname === d.hostname) ?? d) });
  }, [id, name, show]);
  const waiting = env.domains.some(waits);
  useEffect(() => {
    if (!waiting) return;
    void look();
    const timer = setInterval(() => document.visibilityState === "visible" && void look(), LOOK);
    return () => clearInterval(timer);
  }, [waiting, look]);
  return { last, busy, look };
}
type Looking = ReturnType<typeof useLooking>;

function List({ desk, env }: { desk: Desk; env: Env }) {
  const { app, rights, asked, go } = desk;
  const service = app.service.value!;
  const looking = useLooking(desk, env);
  const own = env.domains.filter((d) => d.kind === "custom").sort((a, b) => Number(!!a.redirect_to) - Number(!!b.redirect_to) || b.created_at - a.created_at);
  const given = env.domains.filter((d) => d.kind === "roll");
  // The newest that waits is what somebody came for, until they open or close one.
  const [closed, close] = useState(false);
  const first = own.find(waits)?.hostname;
  const open = asked.item ?? (closed ? undefined : first);
  const toggle = (host: string) => {
    close(open === host);
    go({ item: open === host ? null : host }, true);
  };
  if (service.run.type !== "web") return <Say title="It has no address">{service.run.type === "cron" ? "It runs on a schedule, so nobody asks it for anything." : "It's a worker, so nobody asks it for anything."}</Say>;
  const ports = [env.tcp && (["TCP", env.tcp] as const), env.udp && (["UDP", env.udp] as const)].filter((p): p is readonly ["TCP" | "UDP", string] => !!p);
  return (
    <>
      {rights.deploy && (
        <Add
          desk={desk}
          env={env}
          added={(host) => {
            close(false);
            go({ item: host }, true);
            // DNS is often there already, when it comes from another host of theirs.
            setTimeout(() => void looking.look(), 1200);
          }}
        />
      )}
      {!rights.deploy && desk.can.anywhere.change && (
        <p className="ap-none">
          Only admins change {envName(env.name)}'s domains. <AskAdmins environment={{ name: env.name }} />
        </p>
      )}
      <ul className="ap-hosts">
        {own.map((d) => (
          <Host key={d.hostname} desk={desk} env={env} d={d} open={open === d.hostname} toggle={() => toggle(d.hostname)} looking={looking} />
        ))}
        {given.map((d) => (
          <Given key={d.hostname} desk={desk} host={d.hostname} live={!!env.active} />
        ))}
        {ports.map(([kind, at]) => (
          <li key={kind}>
            <div className="ap-host">
              <i className="ap-dot" data-tone={env.active ? "online" : undefined} />
              <strong>{at}</strong>
              <span>{kind}</span>
              <span className="ap-host-do">
                <CopyIt text={at} />
              </span>
            </div>
          </li>
        ))}
      </ul>
      {!env.domains.length && <Say title="No address yet">It gets one with its first deploy{rights.deploy ? ", and yours can be here before that." : "."}</Say>}
    </>
  );
}

function Add({ desk, env, added }: { desk: Desk; env: Env; added: (host: string) => void }) {
  const { app, rights, asked } = desk;
  const [typed, type] = useState("");
  const [both, setBoth] = useState(true);
  const [busy, setBusy] = useState(false);
  const [wrong, setWrong] = useState<string>();
  /** Somebody else has it: it's theirs until its DNS says otherwise. */
  const [held, setHeld] = useState<string>();
  const field = useRef<HTMLInputElement>(null);
  useEffect(() => {
    if (asked.add) field.current?.focus({ preventScroll: true });
  }, [asked.add]);
  // Pasted out of an address bar, it's still the same name.
  const host = typed.trim().toLowerCase().replace(/^https?:\/\//, "").replace(/[/?#].*$/, "").replace(/\.$/, "");
  const there = env.domains.some((d) => d.hostname === host);
  const pair = NAME.test(host) && !there ? pairOf(host) : undefined;
  const offered = pair && !env.domains.some((d) => d.hostname === pair) ? pair : undefined;

  const save = async () => {
    if (busy || !host) return;
    if (!NAME.test(host)) return setWrong("A name as shop.example.com, or *.example.com for all under it");
    if (there) return setWrong("It's here already");
    setBusy(true);
    setWrong(undefined);
    setHeld(undefined);
    try {
      await asking(`Add ${host}`, () => appsApi.addDomain(app.id, app.name, host));
      type("");
      if (offered && both) {
        let failed = `${host} is added. Couldn't add ${offered}`;
        try {
          await appsApi.addDomain(app.id, app.name, offered);
          failed = `Both are added. Couldn't send ${offered}'s visitors to ${host}`;
          await appsApi.redirectDomain(app.id, app.name, offered, host);
        } catch (e) {
          noticeFailed(failed, e);
        }
      }
      await app.again();
      added(host);
    } catch (e) {
      if (refused(e, "domain_held")) setHeld(host);
      else setWrong(sentence(e instanceof Error ? e.message : String(e)));
    }
    setBusy(false);
  };
  return (
    <form
      className="ap-add-host"
      onSubmit={(e) => {
        e.preventDefault();
        void save();
      }}
    >
      <label htmlFor="ap-host">Add a domain of yours</label>
      <div>
        <input
          id="ap-host"
          ref={field}
          value={typed}
          onChange={(e) => {
            type(e.target.value);
            setWrong(undefined);
            setHeld(undefined);
          }}
          onKeyDown={(e) => {
            if (e.key !== "Escape" || !typed) return;
            e.preventDefault();
            e.stopPropagation();
            type("");
          }}
          placeholder="shop.example.com"
          aria-invalid={!!wrong || undefined}
          aria-describedby="ap-host-says"
          inputMode="url"
          autoCapitalize="off"
          autoComplete="off"
          spellCheck={false}
        />
        <Button type="submit" disabled={!host || busy}>
          <Plus />
          {busy ? "Adding…" : "Add"}
        </Button>
      </div>
      <p id="ap-host-says" role="status" data-bad={!!wrong || undefined}>
        {wrong}
      </p>
      {offered && !wrong && !held && (
        <label className="ap-check">
          <input type="checkbox" checked={both} onChange={(e) => setBoth(e.target.checked)} />
          <span>
            Add {offered} too, and send its visitors to {host}
          </span>
        </label>
      )}
      {held && (rights.manage ? <Claim desk={desk} host={held} done={() => (setHeld(undefined), type(""), added(held))} /> : <p>{held} is on another service of roll. An admin can take it with its DNS. <AskAdmins /></p>)}
    </form>
  );
}

/** A name another environment has, taken by whoever has its DNS. */
function Claim({ desk, host, done }: { desk: Desk; host: string; done: () => void }) {
  const { app } = desk;
  const [record, setRecord] = useState<DnsRecord>();
  const [busy, setBusy] = useState(false);
  const ask = async () => {
    setBusy(true);
    try {
      const r = await asking(`Take ${host} over`, () => appsApi.claimDomain(app.id, app.name, host));
      if (r.claimed) {
        await app.again();
        showNotice({ text: `${host} is this app's now` });
        done();
      } else setRecord({ type: "TXT", ...r.txt, ...(record && { state: "missing", says: "Not there yet. A new one can take a few minutes" }) });
    } catch (e) {
      noticeFailed("Couldn't take it", e);
    }
    setBusy(false);
  };
  return (
    <div className="ap-claim">
      <p>{host} is on another service of roll. If its DNS is yours you can have it here, and it stops answering there.</p>
      {record && <Records of={[record]} />}
      <Button disabled={busy} onClick={() => void ask()}>
        {busy ? "Looking…" : record ? "I've added it, take the domain" : "Show me what to add"}
      </Button>
    </div>
  );
}

function stateOf(d: Domain): { tone?: "online" | "starting" | "failed"; says: string } {
  if (d.status === "failed") return { tone: "failed", says: "Doesn't work" };
  if (d.status === "pending") {
    const { records } = recordsOf(d);
    return { tone: "starting", says: waitsFor(records) };
  }
  if (d.tls === "failed") return { tone: "failed", says: "No certificate" };
  if (d.status === "issuing" || d.tls === "pending") {
    const { records } = recordsOf(d);
    return { tone: "starting", says: records.every((r) => r.state === "found") ? "Getting its certificate" : waitsFor(records) };
  }
  return { tone: "online", says: d.redirect_to ? `Sends visitors to ${d.redirect_to}` : "Works" };
}

function Host({ desk, env, d, open, toggle, looking }: { desk: Desk; env: Env; d: Domain; open: boolean; toggle: () => void; looking: Looking }) {
  const { app, rights } = desk;
  const { tone, says } = stateOf(d);
  const from = env.domains.filter((o) => o.redirect_to === d.hostname).map((o) => o.hostname);
  const remove = async () => {
    const loses = d.status === "active" ? "Visitors get no answer there from now on." : "roll stops looking for it.";
    if (!(await confirmAction(`Remove ${d.hostname}? ${loses}${from.length ? ` ${listed(from)} ${from.length === 1 ? "sends its" : "send their"} visitors there.` : ""} Its DNS stays as it is until you change it.`, { action: "Remove", danger: true }))) return;
    if (await app.act("remove:" + d.hostname, `Couldn't remove ${d.hostname}`, async () => (await appsApi.removeDomain(app.id, app.name, d.hostname), true))) showNotice({ text: `Removed ${d.hostname}` });
  };
  return (
    <li>
      <div className="ap-host" data-open={open || undefined}>
        <i className="ap-dot" data-tone={tone} />
        <button type="button" className="ap-what" aria-expanded={open} onClick={toggle}>
          <strong>{d.hostname}</strong>
        </button>
        <span data-tone={tone}>{says}</span>
        <span className="ap-host-do">
          {d.status === "active" && !d.hostname.startsWith("*.") && (
            <a className="sk-button sk-icon" href={"https://" + d.hostname} target="_blank" rel="noreferrer" title="Open it" aria-label={"Open " + d.hostname}>
              <ArrowUpRight />
            </a>
          )}
          <CopyIt text={d.hostname} />
          {rights.manage && (
            <Menu>
              <MenuTrigger className="sk-button sk-icon" aria-label={"More for " + d.hostname}>
                <Ellipsis />
              </MenuTrigger>
              <MenuPopup align="end">
                <MenuItem variant="destructive" disabled={!!app.acting} onClick={() => void remove()}>
                  <Trash2 />
                  Remove it
                </MenuItem>
              </MenuPopup>
            </Menu>
          )}
        </span>
      </div>
      {open && <div className="ap-host-more">{d.status === "active" ? <Working desk={desk} env={env} d={d} looking={looking} /> : <Waiting desk={desk} d={d} looking={looking} />}</div>}
    </li>
  );
}

/** Its DNS isn't right yet: which record, what's there instead, and roll looks by itself. */
function Waiting({ desk, d, looking }: { desk: Desk; d: Domain; looking: Looking }) {
  const now = useNow(1000);
  const { records, rest } = recordsOf(d);
  const left = d.created_at + KEPT - now;
  const { last } = looking;
  const next = last && `${Math.min(LOOK / 1000, Math.max(1, Math.ceil((last.at + LOOK - now) / 1000)))} s`;
  const proxied = records.some((r) => r.type === "ALIAS" && r.state !== "found");
  const zone = zoneOf(d.hostname);
  return (
    <>
      <p>
        Where {zone}'s DNS is, {toDo(records)}. {proxied && "ALIAS is called ANAME or CNAME flattening at some. "}Some want the name without {zone} at its end.
      </p>
      <Records of={records} />
      {rest && <p className="ap-host-wrong">{sentence(rest)}</p>}
      <div className="ap-looks">
        <span>{looking.busy || !last ? "Looking…" : last.failed ? `Couldn't look. It tries again in ${next}` : `Looked ${span(now - last.at)} ago, again in ${next}`}</span>
        <button type="button" className="sk-button" disabled={looking.busy} onClick={() => void looking.look()}>
          <RefreshCw />
          Look now
        </button>
      </div>
      {desk.rights.deploy && !d.hostname.startsWith("*.") && <AtProvider desk={desk} d={d} records={records} />}
      {left > 0 && <p className="ap-quiet">If it isn't found in {left > 2 * 86_400_000 ? `${Math.round(left / 86_400_000)} days` : span(left)}, roll takes it off this list.</p>}
    </>
  );
}

/** It answers: where its visitors go, and its certificate. */
function Working({ desk, env, d, looking }: { desk: Desk; env: Env; d: Domain; looking: Looking }) {
  const { app, rights } = desk;
  const service = app.service.value!;
  const unseen = recordsOf(d).records.filter((r) => r.state !== "found");
  // Only to one that serves the app itself: no chains, and none to one that's sent here.
  const others = env.domains.filter((o) => o !== d && o.status === "active" && !o.redirect_to && !o.hostname.startsWith("*."));
  const sent = env.domains.some((o) => o.redirect_to === d.hostname);
  const to = async (host: string | null) => {
    const was = d.redirect_to ?? null;
    const set = (h: string | null) => appsApi.redirectDomain(app.id, app.name, d.hostname, h);
    if (await app.act("to:" + d.hostname, `Couldn't change where ${d.hostname} goes`, () => set(host))) showNotice({ text: host ? `${d.hostname} sends its visitors to ${host}` : `${d.hostname} shows the app`, action: { label: "Undo", run: () => void app.act("to:" + d.hostname, "Couldn't undo it", () => set(was)) } });
  };
  const port = async (n: number | null) => {
    if (n !== null && !(await confirmAction(`Send ${d.hostname} to the app's port ${n}? It answers with an error until the next deploy opens that port.`, { action: "Send it there" }))) return;
    if (await app.act("port:" + d.hostname, `Couldn't change ${d.hostname}'s port`, () => appsApi.domainPort(app.id, app.name, d.hostname, n))) showNotice({ text: n ? `${d.hostname} goes to port ${n} from the next deploy` : `${d.hostname} goes to the app's own port` });
  };
  return (
    <>
      {unseen.length > 0 && (
        <>
          <p>
            Where {zoneOf(d.hostname)}'s DNS is, {toDo(unseen)}. Its certificate waits for that.{unseen.some((r) => r.type === "TXT") && " Where that's Cloudflare, the TXT isn't needed."}
          </p>
          <Records of={unseen} />
        </>
      )}
      {d.tls === "pending" && (
        <div className="ap-looks" role="status">
          <span>{unseen.length ? "roll goes on looking by itself. It takes a minute or two." : d.tls_error ? sentence(d.tls_error) : "Found. Its certificate takes a minute or two."}</span>
          <button type="button" className="sk-button" disabled={looking.busy} onClick={() => void looking.look()}>
            <RefreshCw />
            Look now
          </button>
        </div>
      )}
      {d.tls === "failed" && (
        <div className="ap-looks">
          <span className="ap-host-wrong">{sentence(d.tls_error ?? "It couldn't get a certificate.")}</span>
          <Button disabled={looking.busy || !!app.acting} onClick={() => void app.act("look", "Couldn't try again", () => appsApi.verifyDomain(app.id, app.name, d.hostname))}>
            Try again
          </Button>
        </div>
      )}
      <Fact name="Its visitors">
        {rights.deploy && !sent && others.length > 0 ? (
          <Pick plain label={`Where ${d.hostname}'s visitors go`} value={d.redirect_to ?? ""} options={[["", "See the app"], ...others.map((o) => [o.hostname, `Go to ${o.hostname}`] as const)]} onChange={(h) => void to(h || null)} />
        ) : (
          <b>{d.redirect_to ? `Go to ${d.redirect_to}` : "See the app"}</b>
        )}
      </Fact>
      {!d.redirect_to && env.egress?.mode !== "roll" && (rights.deploy || d.port) && (
        <Fact name="The app's port">
          {rights.deploy ? (
            <TextField key={d.port ?? 0} name="The app's port" value={d.port ? String(d.port) : ""} placeholder={env.port ?? service.run.port ? `Its own, ${env.port ?? service.run.port}` : "Its own"} wrong={(v) => (!v || (/^\d+$/.test(v) && +v > 0 && +v < 65536) ? undefined : "A number up to 65535")} save={(v) => void port(v ? +v : null)} />
          ) : (
            <b>{d.port}</b>
          )}
        </Fact>
      )}
      {d.tls === "issued" && (
        <Fact name="Certificate">
          <b>Issued, and renewed by itself</b>
        </Fact>
      )}
    </>
  );
}

const PROVIDERS: { id: DnsProvider; name: string; says: string; token?: { key: string; like: RegExp }; fields?: { key: string; name: string; like: string; may?: boolean }[] }[] = [
  { id: "cloudflare", name: "Cloudflare", says: "With an API token of yours that may edit this zone's DNS (Zone, DNS, Edit). It's read from Secrets as you, for this once, and not kept.", token: { key: "cloudflare_token", like: /CLOUDFLARE|(^|_)CF_/i } },
  {
    id: "route53",
    name: "Route 53",
    says: "Without a key. Make a role that trusts roll's issuer for this environment, with the audience roll-apps-dns, and may list and change the zone's records.",
    fields: [
      { key: "role_arn", name: "Role", like: "arn:aws:iam::123456789012:role/roll-dns" },
      { key: "hosted_zone_id", name: "Hosted zone", like: "Z0123456789ABC" },
    ],
  },
  {
    id: "clouddns",
    name: "Google",
    says: "Without a key. The pool's provider has to trust roll's issuer for this environment, with the audience roll-apps-dns, and that identity or the service account may change the zone's records.",
    fields: [
      { key: "workload_identity_provider", name: "Identity provider", like: "projects/1234/locations/global/workloadIdentityPools/roll/providers/roll-apps" },
      { key: "project", name: "Project", like: "acme-prod" },
      { key: "managed_zone", name: "Zone", like: "acme-example" },
      { key: "service_account", name: "Service account", like: "Not needed", may: true },
    ],
  },
  { id: "digitalocean", name: "DigitalOcean", says: "With an API token of yours that may change domains. It's read from Secrets as you, for this once, and not kept.", token: { key: "digitalocean_token", like: /DIGITAL_?OCEAN|(^|_)DO_/i } },
];

/** The records written where the domain's DNS is, for whoever would rather not. */
function AtProvider({ desk, d, records }: { desk: Desk; d: Domain; records: readonly DnsRecord[] }) {
  return (
    <Folded title={records.length > 1 ? "Let roll add them" : "Let roll add it"} says="At Cloudflare and 3 more">
      <Written desk={desk} d={d} />
    </Folded>
  );
}
function Written({ desk, d }: { desk: Desk; d: Domain }) {
  const { app, project, show } = { ...desk, show: desk.app.show };
  const [id, choose] = useState<DnsProvider>("cloudflare");
  const [typed, type] = useState<Record<string, string>>({});
  const [busy, setBusy] = useState(false);
  const [wrong, setWrong] = useState<{ says: string; replace?: boolean }>();
  const [names, setNames] = useState<readonly string[]>([]);
  // Names only: which of the project's secrets could be the token.
  useEffect(() => {
    let gone = false;
    secretsApi(project.id).grid("/").then((g) => !gone && setNames(g.rows.map((r) => r.key)), () => {});
    return () => void (gone = true);
  }, [project.id]);
  const p = PROVIDERS.find((x) => x.id === id)!;
  const fields = p.token ? [{ key: p.token.key, name: "Token", like: `roll://${app.name}/API_TOKEN`, may: false }] : p.fields!;
  const of = (key: string) => (typed[key] ?? "").trim();
  const ready = fields.every((f) => f.may || of(f.key)) && (!p.token || of(p.token.key).startsWith("roll://"));
  const offered = p.token ? names.filter((n) => p.token!.like.test(n)).slice(0, 4) : [];
  const write = async (replace = false) => {
    if (!ready || busy) return;
    setBusy(true);
    setWrong(undefined);
    try {
      const now = await asking(`Write ${d.hostname}'s records at ${p.name}`, () => appsApi.configureDomain(app.id, app.name, d.hostname, { provider: id, ...Object.fromEntries(fields.flatMap((f) => (of(f.key) ? [[f.key, of(f.key)]] : []))) } as DnsAt, replace));
      show({ domains: app.env.value!.domains.map((o) => (o.hostname === now.hostname ? now : o)) });
      showNotice({ text: now.status === "active" ? `${d.hostname} was found` : `Added at ${p.name}. roll looks until it's found` });
    } catch (e) {
      setWrong({ says: sentence(e instanceof Error ? e.message : String(e)).replace(/: send replace: true.*$/, ""), replace: refused(e, "dns_conflict") });
    }
    setBusy(false);
  };
  return (
    <form
      className="ap-provider"
      onSubmit={(e) => {
        e.preventDefault();
        void write();
      }}
    >
      <Choice label="Where its DNS is" value={id} options={PROVIDERS.map((x) => [x.id, x.name] as const)} onChange={(v) => (choose(v), setWrong(undefined))} />
      <p>{p.says}</p>
      {fields.map((f) => (
        <label key={f.key}>
          <span>{f.name}</span>
          <input value={typed[f.key] ?? ""} placeholder={f.like} onChange={(e) => (type({ ...typed, [f.key]: e.target.value }), setWrong(undefined))} autoComplete="off" spellCheck={false} />
        </label>
      ))}
      {offered.length > 0 && !of(p.token!.key) && (
        <div className="ap-offered">
          {offered.map((n) => (
            <button key={n} type="button" onClick={() => type({ ...typed, [p.token!.key]: rollRef(app.name, "/", n) ?? "" })}>
              {n}
            </button>
          ))}
        </div>
      )}
      {isTop(d.hostname) && id !== "cloudflare" && <p>{p.name} has no such record for the top of a domain. Use a name under it, as www.</p>}
      {wrong && (
        <p className="ap-host-wrong" role="alert">
          {wrong.says}
        </p>
      )}
      <div>
        {wrong?.replace && (
          <Button type="button" disabled={busy} onClick={() => void write(true)}>
            Take those out and add roll's
          </Button>
        )}
        {!wrong?.replace && (
          <Button type="submit" disabled={!ready || busy}>
            {busy ? "Adding…" : "Add at " + p.name}
          </Button>
        )}
      </div>
    </form>
  );
}

/** The one roll gave it. */
function Given({ desk, host, live }: { desk: Desk; host: string; live: boolean }) {
  const { app, rights } = desk;
  const [label, end] = [host.split(".")[0], host.slice(host.indexOf("."))];
  const [typed, type] = useState<string>();
  const [wrong, setWrong] = useState<string>();
  const [busy, setBusy] = useState(false);
  const stop = () => {
    type(undefined);
    setWrong(undefined);
  };
  const save = async () => {
    const next = typed!.trim();
    if (next === label) return stop();
    if (!OWN.test(next)) return setWrong("3 to 56 of a to z, 0 to 9 and -, and not a - at its start or end");
    if (!(await confirmAction(`Change its address to ${next}${end}? ${host} stops answering at once, and somebody else can take it.`, { action: "Change it", danger: true }))) return;
    setBusy(true);
    try {
      await asking(`Change its address to ${next}${end}`, () => appsApi.putEnvironment(app.id, app.name, { hostname: next }));
      await app.again();
      stop();
      showNotice({ text: "Changed. The app itself hears of its new address with its next deploy" });
    } catch (e) {
      setWrong(refused(e, "name_taken") ? "Somebody has that one" : sentence(e instanceof Error ? e.message : String(e)));
    }
    setBusy(false);
  };
  return (
    <li>
      <div className="ap-host" data-open={typed !== undefined || undefined}>
        <i className="ap-dot" data-tone={live ? "online" : undefined} />
        <strong>{host}</strong>
        <span>Given by roll</span>
        <span className="ap-host-do">
          <a className="sk-button sk-icon" href={"https://" + host} target="_blank" rel="noreferrer" title="Open it" aria-label={"Open " + host}>
            <ArrowUpRight />
          </a>
          <CopyIt text={host} />
          {rights.deploy && (
            <button type="button" className="sk-button sk-icon" title="Change it" aria-label={"Change " + host} onClick={() => (type(typed === undefined ? label : undefined), setWrong(undefined))}>
              <Pencil />
            </button>
          )}
        </span>
      </div>
      {typed !== undefined && (
        <form
          className="ap-rename"
          onKeyDown={(e) => {
            if (e.key !== "Escape") return;
            e.preventDefault();
            e.stopPropagation();
            stop();
          }}
          onSubmit={(e) => {
            e.preventDefault();
            void save();
          }}
        >
          <span>
            <input autoFocus value={typed} aria-label="Its name" aria-invalid={!!wrong || undefined} aria-describedby={wrong ? "ap-rename-wrong" : undefined} autoCapitalize="off" autoComplete="off" spellCheck={false} onChange={(e) => (type(e.target.value.toLowerCase()), setWrong(undefined))} />
            <i>{end}</i>
          </span>
          <button type="button" className="sk-button" onClick={stop}>
            Cancel
          </button>
          <Button type="submit" disabled={busy || !typed}>
            {busy ? "Changing…" : "Change it"}
          </Button>
          {wrong && (
            <p id="ap-rename-wrong" className="ap-host-wrong" role="alert">
              {wrong}
            </p>
          )}
        </form>
      )}
    </li>
  );
}
