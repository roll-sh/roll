import { useEffect, useState } from "react";
import { parseRoutes, secretProblem } from "@/components/apps/private-network";
import { confirmAction } from "@/components/confirm-dialog";
import { appsApi, type PrivateNetwork } from "@/lib/apps-api";
import { env as envPath } from "@/lib/apps-services";
import { setKnown, useKnown } from "@/lib/known";
import { toDo } from "@/lib/reauth";
import { ApiError, callQuiet } from "@/lib/roll-api";
import { secretsApi } from "@/lib/secrets-api";
import { rollRef } from "@/lib/secrets-ref";
import { AddButton, Choice, Line, Lines, Setting } from "../settings";
import { useCopied } from "../top-row";
import { listed } from "./model";
import type { Settings } from "./settings-save";
import { AddForm, Ask, Copied, Either, Field, InPlace, Is, Names, Unread } from "./settings-parts";
import { envName } from "./words";

type Props = { s: Settings };
/** A name of two parts or more, or `*.` and one: never an address. */
const HOST = /^(\*\.)?([a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?\.)+(?!\d+$)[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$/;
const aHost = (v: string) => (HOST.test(v.toLowerCase()) ? undefined : "A name such as api.stripe.com, or *.sentry.io for everything under it");

/** Where its code can go, and from where the others see it come. */
export function Network({ s }: Props) {
  const { service, env, may, put } = s;
  const own = { may: may.deploy };
  const closed = env.egress?.mode === "roll";
  const hosts = env.egress?.hosts ?? [];
  const reach = (to: string[] | null, say: string) => put({ egress: to && { mode: "roll", hosts: to } }, say, { was: { egress: closed ? { mode: "roll", hosts } : null }, shown: { egress: { mode: to ? "roll" : "open", hosts: to ?? [] } } });
  const refused = closed ? (env.egress_refused ?? []).filter((r) => !hosts.includes(r.host)) : [];
  const ips = env.egress_ips ?? [];
  const [connecting, connect] = useState(false);
  return (
    <>
      <Either
        {...own}
        name="What its code can reach"
        hint={closed ? "This project, its databases, and what you list." : "Everything on the internet, and this project."}
        value={closed ? "roll" : "open"}
        options={[["open", "Anything"], ["roll", "Only what's listed"]]}
        set={(v) => reach(v === "roll" ? hosts : null, v === "roll" ? "Only this project, from the next deploy" : "Anything, from the next deploy")}
      />
      {closed && (
        <>
          <Names {...own} name="Outside this project" hint={`${hosts.length ? "Anything else" : "Nothing yet, so anything"} it calls fails${env.needs_deploy ? " from the next deploy" : ""}.`} all={hosts} add="Add a host" example="api.stripe.com" wrong={aHost} set={(all) => reach(all.map((h) => h.toLowerCase()), "From the next deploy")} />
          <Setting name="Its builds get no secret variables" hint="One that needs a password, for a private package for example, fails while this is on." />
        </>
      )}
      {refused.length > 0 && (
        <Setting name="It was stopped from reaching" hint="Since the list last changed.">
          <Lines>
            {refused.map((r) => (
              <Line key={r.host}>
                <code data-wide>{r.host}</code>
                <span className="ls-gap" />
                {r.private ? (
                  <span>
                    On a private network
                    {may.manage && (
                      <>
                        {". "}
                        <button type="button" className="ap-goes" onClick={() => connect(true)}>
                          Connect yours
                        </button>
                      </>
                    )}
                  </span>
                ) : (
                  may.deploy && (
                    <button type="button" className="ls-button" onClick={() => reach([...hosts, r.host], `It can reach ${r.host} from the next deploy`)}>
                      Allow it
                    </button>
                  )
                )}
              </Line>
            ))}
          </Lines>
        </Setting>
      )}
      {closed && env.intercepted && (
        <Setting
          name="Keys its code never sees"
          hint={`roll puts them in on the way out, only for the hosts they're for.${env.intercepted.refused?.length ? ` Refused lately: ${listed(env.intercepted.refused.slice(-3))}.` : ""}`}
          control={<Is>{`${env.intercepted.swapped.toLocaleString("en-US")} times`}</Is>}
        />
      )}
      <Setting
        name="Where it calls from"
        hint={`For a partner's or a database's list of who may come in.${!ips.length ? "" : env.egress_stable ? " These stay the same." : " These can change."}`}
        control={ips.length > 1 ? <CopyAll text={ips.join("\n")} /> : !ips.length && <Is>This roll doesn't say</Is>}
      >
        {ips.length > 0 && (
          <Lines>
            {ips.map((ip) => (
              <Line key={ip}>
                <Copied text={ip} />
                <span className="ls-gap" />
              </Line>
            ))}
          </Lines>
        )}
      </Setting>
      <Tunnel s={s} open={connecting} setOpen={connect} />
    </>
  );
}

/** All of them, a line each, as the lists they go in take them. */
function CopyAll({ text }: { text: string }) {
  const [copied, copy] = useCopied();
  return (
    <button type="button" className="ls-button" onClick={() => copy(text)}>
      {copied ? "Copied" : "Copy all"}
    </button>
  );
}

const KIND = { wireguard: "WireGuard", tailscale: "Tailscale" } as const;
/** Into the customer's own network, through a tunnel whose key stays in Secrets. */
function Tunnel({ s, open, setOpen }: Props & { open: boolean; setOpen: (open: boolean) => void }) {
  const { service, env, may, act } = s;
  const path = `${envPath(service.id, env.name)}/private-network`;
  const net = useKnown<PrivateNetwork | null>(path, {
    every: 30_000,
    read: () =>
      callQuiet<PrivateNetwork>(path).catch((e: unknown) => {
        if (e instanceof ApiError && e.status === 404) return null;
        throw e;
      }),
  });
  const now = net.value;
  if (now === undefined) return net.error && may.manage ? <Unread name="Your own network" again={net.again} /> : null;
  if (!now && !may.manage) return null;
  const failed = now?.status.startsWith("failed");
  return (
    <Setting
      name="Your own network"
      hint={now ? (failed ? undefined : now.status === "running" ? `Connected with ${KIND[now.kind]}.` : `With ${KIND[now.kind]}, from the next deploy.`) : "A way in for its code, with WireGuard or Tailscale. To a database in your office, for example."}
      control={
        now &&
        may.manage &&
        !open && (
          <>
            <button type="button" className="ls-button" data-quiet onClick={() => setOpen(true)}>
              Change
            </button>
            <button type="button"
              className="ls-button"
              onClick={async () => {
                if (await confirmAction(`Disconnect ${envName(env.name)} from your network? Its code can't reach ${listed(now.routes.map((r) => r.name))} any more, starting now. The key stays in Secrets.`, { action: "Disconnect it" }))
                  act(() => appsApi.deletePrivateNetwork(service.id, env.name).then(() => setKnown<PrivateNetwork | null>(path, () => null)), "It's disconnected", `Disconnect ${envName(env.name)}'s private network`);
              }}
            >
              Disconnect
            </button>
          </>
        )
      }
    >
      {failed && (
        <p className="ap-wrong" role="alert">
          It can't connect: {now!.status.replace(/^failed:?\s*/, "")}
        </p>
      )}
      {open ? (
        <Connect s={s} was={now} path={path} close={() => setOpen(false)} />
      ) : now ? (
        <Lines>
          {now.routes.map((r) => (
            <Line key={r.name}>
              <code data-wide>{r.name}</code>
              <span className="ls-gap" />
              <span>to</span>
              <code>{r.target}</code>
            </Line>
          ))}
          <Line>
            <span>Its key</span>
            <span className="ls-gap" />
            <code>{now.secret}</code>
          </Line>
        </Lines>
      ) : (
        <AddButton onClick={() => setOpen(true)}>Connect it</AddButton>
      )}
    </Setting>
  );
}

const MAYBE = { wireguard: /WIREGUARD|(^|_)WG(_|$)/i, tailscale: /TAILSCALE|(^|_)TS_/i };
/** What's typed can still become a reference. Anything else is the key itself, which isn't kept here. */
const pointing = (v: string) => (v.length < 7 ? "roll://".startsWith(v) : v.startsWith("roll://"));
function Connect({ s: { service, env, desk }, was, path, close }: Props & { was: PrivateNetwork | null; path: string; close: () => void }) {
  const [kind, choose] = useState<PrivateNetwork["kind"]>(was?.kind ?? "wireguard");
  const [secret, type] = useState(was?.secret ?? "");
  const [dropped, drop] = useState(false);
  const [names, setNames] = useState<readonly string[]>([]);
  const { project } = desk;
  // Names only: which of the project's secrets could be the key.
  useEffect(() => {
    let gone = false;
    secretsApi(project.id).grid("/").then((g) => !gone && setNames(g.rows.map((r) => r.key)), () => {});
    return () => void (gone = true);
  }, [project.id]);
  const offered = secret ? [] : names.filter((n) => MAYBE[kind].test(n)).slice(0, 4);
  const what = kind === "tailscale" ? "auth key" : "config";
  return (
    <InPlace
      close={close}
      verb={was ? "Save" : "Connect"}
      under={dropped ? `That was the ${what} itself, so it wasn't kept. Put it in Secrets and point at it here.` : kind === "tailscale" ? "The key has to be reusable and ephemeral. Each start is a new machine in your tailnet." : "The names answer inside this environment. Each one's address has to be in the config's AllowedIPs."}
      save={async (said) => {
        const no = secretProblem(secret.trim(), env.name);
        if (!secret.trim() || no) return `Point at a secret of ${envName(env.name)}, as roll://${env.name}/${kind === "tailscale" ? "TS_KEY" : "WG"}`;
        const server = kind === "tailscale" ? said("server") : "";
        if (server && !/^https?:\/\/[^/\s"'\\`$;&|]\S*$/.test(server)) return "The server is a whole address, as https://headscale.acme.com";
        const { routes, problems } = parseRoutes(said("routes"), kind);
        if (problems.length) return problems[0];
        if (!routes.length) return "Name at least one thing it should reach";
        const now = await toDo(`Connect ${envName(env.name)} to a private network`, () => appsApi.setPrivateNetwork(service.id, env.name, { secret: secret.trim(), routes, kind, ...(server && { login_server: server }) }));
        setKnown<PrivateNetwork | null>(path, () => now);
      }}
    >
      <Choice label="With" value={kind} options={Object.entries(KIND) as [PrivateNetwork["kind"], string][]} onChange={choose} />
      <Ask what={kind === "tailscale" ? "Auth key" : "Its config"}>
        <Field
          name="secret"
          says={`roll://${env.name}/${kind === "tailscale" ? "TS_KEY" : "WG"}`}
          aria-label={`Where its ${what} is`}
          autoFocus
          value={secret}
          onChange={(e) => {
            const ok = pointing(e.target.value);
            type(ok ? e.target.value : "");
            drop(!ok);
          }}
        />
      </Ask>
      {offered.length > 0 && (
        <div className="ap-offered">
          {offered.map((n) => (
            <button key={n} type="button" onClick={() => type(rollRef(env.name, "/", n) ?? "")}>
              {n}
            </button>
          ))}
        </div>
      )}
      {kind === "tailscale" && (
        <Ask what="Its server">
          <Field name="server" says="Only if it isn't Tailscale's own" aria-label="Its server" defaultValue={was?.login_server ?? ""} />
        </Ask>
      )}
      <Ask what="What it reaches">
        <textarea name="routes" rows={3} aria-label="What it reaches, one in each line" placeholder={kind === "tailscale" ? "api.acme.corp=api.tail1234.ts.net:443" : "db.acme.corp=10.0.3.4:5432"} defaultValue={was?.routes.map((r) => `${r.name}=${r.target}`).join("\n")} spellCheck={false} autoComplete="off" />
      </Ask>
    </InPlace>
  );
}
