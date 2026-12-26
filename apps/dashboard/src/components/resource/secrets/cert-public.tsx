import { useEffect, useRef, useState } from "react";
import { confirmAction } from "@/components/confirm-dialog";
import { useLeaveGuard } from "@/lib/drafts";
import { useKnown } from "@/lib/known";
import type { AwsRole, NewPublicCert, PublicCert, PublicCertChange, RevokePublicCert } from "@/lib/secrets-api";
import { showNotice } from "@/lib/notice";
import { send } from "@/lib/secrets-call";
import { agoMs, untilMs } from "@/lib/time";
import { usePageAddress } from "../address";
import { AskAdmins } from "../people";
import { Choice, Pick as Choose } from "../settings";
import { Fact, Typed } from "../values";
import { PutInSecrets } from "./cert-put";
import { authorities, authority, calledAfter, fills, held, list, nameWrong, ordering, reasons, reasonSays, webWrong } from "./certs";
import { Ask, CertForm, InSecrets, Made, marks, numberWrong, useDo, useFields, type Of } from "./certs-form";
import { Code } from "./connect";
import { pathOf, read } from "./data";
import { Input } from "./let-in";
import type { Room } from "./several";
import { readers, useServices } from "./used";
import { Raw } from "./raw";
import { plainly } from "./reason";
import { useWho } from "./who";
import { listed, many, when } from "./words";

type Dns = PublicCert["dns_provider"];
const dns: readonly (readonly [Dns, string])[] = [["cloudflare", "Cloudflare"], ["route53", "Route 53"], ["rfc2136", "Your own"]];
const rights = (role: boolean) => ({
  says: `The ${role ? "role" : "key"} has to allow this, with your zone's id`,
  run: JSON.stringify({ Version: "2012-10-17", Statement: [{ Effect: "Allow", Action: ["route53:ChangeResourceRecordSets", "route53:ListResourceRecordSets"], Resource: "arn:aws:route53:::hostedzone/YOUR_ZONE_ID" }, { Effect: "Allow", Action: ["route53:ListHostedZonesByName", "route53:GetChange"], Resource: "*" }] }, null, 2),
});

/** For BIND, whose policies are for each name. */
const lets = (key: string, domains: string) => `update-policy { ${[...new Set(list(domains || "example.com").map((d) => d.replace(/^\*\./, "")))].map((d) => `grant ${key || "roll-acme"} name _acme-challenge.${d}. TXT;`).join("\n  ")} };`;

const blank = { domains: "", ca: authorities[0].url as string, dns: "cloudflare" as string, by: "role" as string, role: "", key: "", server: "", zone: "", key_name: "", algorithm: "hmac-sha256" as string, kid: "", hmac: "", name: "", days: "" };
/** What was typed when somebody went to add an AWS role first, without what's secret in it. */
let left: { project: string; v: typeof blank } | undefined;

/** A certificate for domains of theirs, or what can be changed of one. */
export function PublicForm({ project, editing, back, done }: { project: string; editing?: PublicCert; back: () => void; done: (id: string) => void }) {
  const { go } = usePageAddress();
  const start = useRef(
    editing
      ? { ...blank, ...editing.rfc2136, domains: editing.domains.join(", "), ca: editing.directory_url, dns: editing.dns_provider, by: editing.aws_role ? "role" : "key", role: editing.aws_role ?? "", name: editing.name, days: String(editing.rotate_days ?? "") }
      : left?.project === project
        ? left.v
        : blank,
  ).current;
  useEffect(() => void (left = undefined), []);
  const { v, set } = useFields(start);
  const roles = useKnown<AwsRole[]>(v.dns === "route53" ? `${pathOf(project)}/aws-roles` : null, { read: () => read(`${pathOf(project)}/aws-roles`) }).value;
  const byRole = v.dns === "route53" && v.by === "role";
  const role = v.role || roles?.[0]?.name || "";
  const eab = !editing && !!authorities.find((a) => a.url === v.ca)?.eab;
  const other = !!editing && (v.domains !== start.domains || !!v.key.trim() || (byRole && role !== (editing.aws_role ?? "")) || (v.dns === "rfc2136" && [v.server, v.zone, v.key_name, v.algorithm].join() !== [start.server, start.zone, start.key_name, start.algorithm].join()));
  const name = v.name.trim() || calledAfter(v.domains, "web");
  const needs = (x: string) => (x.trim() ? undefined : "It's needed");
  /** One that's there keeps what it has, unless it signs in another way from now on. */
  const keyWrong = byRole ? undefined : v.key.trim() || (editing && (v.dns !== "route53" || !editing.aws_role)) ? (v.dns === "route53" && v.key.trim() && !/^[A-Z0-9]{16,}:\S+$/.test(v.key.trim()) ? "The key's id, a colon and the key" : undefined) : "It's needed";
  useLeaveGuard((!byRole && !!v.key) || (eab && !!v.hmac));
  const own = v.dns === "rfc2136";
  const wrong = { domains: list(v.domains).length ? webWrong(v.domains) : "Say which", key: keyWrong, role: byRole && !role ? "Add a role first" : undefined, server: own ? needs(v.server) : undefined, zone: own ? needs(v.zone) : undefined, key_name: own ? needs(v.key_name) : undefined, kid: eab ? needs(v.kid) : undefined, hmac: eab ? needs(v.hmac) : undefined };
  const days = numberWrong(v.days, 1, 365);
  const secret = own ? { label: "TSIG key", placeholder: "Its secret, in base64" } : v.dns === "cloudflare" ? { label: "API token", placeholder: "From your Cloudflare profile" } : { label: "Access key", placeholder: "ACCESS_KEY_ID:SECRET_ACCESS_KEY" };
  const target = { server: v.server.trim(), zone: v.zone.trim(), key_name: v.key_name.trim(), algorithm: v.algorithm as "hmac-sha256" | "hmac-sha512" };

  const save = async () => {
    const at = `${pathOf(project)}/public-certs`;
    const login = { ...(byRole ? { aws_role: role } : v.key.trim() && { dns_credential: v.key.trim() }), ...(own && { rfc2136: target }) };
    if (editing) {
      const change: PublicCertChange = { ...(v.name.trim() !== editing.name && { name }), ...(v.domains !== start.domains && { domains: list(v.domains) }), ...(v.days !== start.days && { rotate_days: v.days.trim() ? +v.days : null }), ...(other && (v.key.trim() || byRole || own) && login) };
      if (Object.keys(change).length) await send("PATCH", `${at}/${encodeURIComponent(editing.id)}`, change);
      return done(editing.id);
    }
    const body: NewPublicCert = { name, directory_url: v.ca, domains: list(v.domains), dns_provider: v.dns as Dns, ...login, ...(eab && { eab_kid: v.kid.trim(), eab_hmac_key: v.hmac.trim() }), ...(v.days.trim() && { rotate_days: +v.days }) };
    done((await send<PublicCert>("POST", at, body)).id);
  };
  return (
    <CertForm
      head={editing ? undefined : { mark: marks.web, title: "A certificate browsers trust", does: "roll proves the domain is yours with a DNS record, and renews it in time" }}
      back={back}
      say={editing ? `Change ${editing.name}` : `Add ${name}`}
      word={editing ? "Save" : "Get it"}
      doing="Checking the DNS…"
      wrong={Object.values(wrong).some(Boolean)}
      rareWrong={days || nameWrong(name)}
      save={save}
      note={other ? "A new certificate is made with this now. The one there is works until then" : undefined}
      rare={(tried) => (
        <>
          <Input field={{ id: "name", label: "Name", placeholder: name }} value={v.name} set={set("name")} shown={tried ? nameWrong(name) : undefined} />
          <Input field={{ id: "days", label: "Renew after days", placeholder: "roll picks the day" }} value={v.days} set={set("days")} shown={tried ? days : undefined} />
        </>
      )}
    >
      {(tried) => {
        const shown = (k: keyof typeof wrong) => (tried ? wrong[k] : undefined);
        return (
          <>
            <Input field={{ id: "domains", label: "Domains", placeholder: "example.com, *.example.com" }} value={v.domains} set={set("domains")} auto shown={shown("domains")} />
            {!editing && (
              <>
                <Ask label="From" hint={/to try it/.test(authority(v.ca)) ? "Browsers don't trust these. For seeing whether it works" : undefined}>
                  <Choose label="From" value={v.ca} options={authorities.map((a) => [a.url, a.name] as const)} onChange={set("ca")} />
                </Ask>
                {eab && (
                  <>
                    <Input field={{ id: "kid", label: "Key ID", placeholder: "Of your account there", hint: `${authority(v.ca).replace(/,.*/, "")} calls it an EAB key` }} value={v.kid} set={set("kid")} shown={shown("kid")} />
                    <Ask label="HMAC key" wrong={shown("hmac")}>
                      <Typed value={v.hmac} set={set("hmac")} label="HMAC key" placeholder="Shown with the key ID" />
                    </Ask>
                  </>
                )}
                <Ask label="DNS is at">
                  <Choice label="DNS is at" value={v.dns} options={dns} onChange={set("dns")} />
                </Ask>
              </>
            )}
            {v.dns === "route53" && (
              <Ask label="Signs in with">
                <Choice label="Signs in with" value={v.by} options={[["role", "An AWS role"], ["key", "An access key"]]} onChange={set("by")} />
              </Ask>
            )}
            {byRole && (
              <Ask label="Role" wrong={roles?.length ? undefined : shown("role")}>
                <div className="sk-choose">
                  {roles?.length ? (
                    <Choose label="Role" value={role} options={roles.map((r) => [r.name, r.name] as const)} onChange={set("role")} />
                  ) : (
                    roles && (
                      <button
                        type="button"
                        className="sk-link"
                        onClick={() => {
                          left = { project, v: { ...v, key: "", hmac: "" } };
                          go({ place: "sources", item: "new-aws" });
                        }}
                      >
                        Add an AWS role first
                      </button>
                    )
                  )}
                </div>
              </Ask>
            )}
            {own && (
              <>
                <Input field={{ id: "server", label: "Server", placeholder: "ns1.example.com:53", hint: "It has to take updates over DNS (RFC 2136)" }} value={v.server} set={set("server")} shown={shown("server")} />
                <Input field={{ id: "zone", label: "Zone", placeholder: "example.com" }} value={v.zone} set={set("zone")} shown={shown("zone")} />
                <Input field={{ id: "key_name", label: "TSIG key's name", placeholder: "roll-acme" }} value={v.key_name} set={set("key_name")} shown={shown("key_name")} />
                <Ask label="Signed with">
                  <Choice label="Signed with" value={v.algorithm} options={[["hmac-sha256", "SHA-256"], ["hmac-sha512", "SHA-512"]]} onChange={set("algorithm")} />
                </Ask>
              </>
            )}
            {!byRole && (
              <Ask label={secret.label} wrong={shown("key")} hint={v.dns === "cloudflare" ? "It needs Zone, DNS, Edit on that zone" : undefined}>
                <Typed value={v.key} set={set("key")} label={secret.label} placeholder={editing && !keyWrong ? "The one it has stays" : secret.placeholder} />
              </Ask>
            )}
            {own && !editing && (
              <section className="sk-trusts sk-inset">
                <h3>Its key has to be allowed this. For BIND, in the zone</h3>
                <Code>{lets(v.key_name.trim(), webWrong(v.domains) ? "" : v.domains)}</Code>
              </section>
            )}
            {v.dns === "route53" && !editing && (
              <section className="sk-trusts sk-inset">
                <h3>{rights(byRole).says}</h3>
                <Code>{rights(byRole).run}</Code>
              </section>
            )}
          </>
        );
      }}
    </CertForm>
  );
}

export function PublicOpened({ room, x, again }: Of<PublicCert>) {
  const { of, project, can } = room;
  const { busy, run } = useDo(async () => (of.changed(), await again()));
  const [doing, setDoing] = useState<"change" | "put" | Revoking>();
  const path = `${pathOf(project.id)}/public-certs/${encodeURIComponent(x.id)}`;
  const close = () => setDoing(undefined);
  const taken = fills(of.secrets, x.id).length > 0;
  const waits = held(x);
  const holds = waits.some((r) => r.state === "held");
  // Only the one in use and the one before can be named to it.
  const leaked = waits.find((r) => r.state === "held" && (r.serial === x.serial || r.serial === x.previous_serial));
  const failing = x.status === "failing";
  const told = plainly(x.last_error ?? "", { who: useWho(), what: x.name });
  // Whether it was the authority or the domain's DNS that said no isn't told apart.
  const why = told?.more ? undefined : told;
  const held_ = !!x.renew_after && x.renew_after > Date.now();
  const remove = async () => {
    if (!(await confirmAction(`Delete ${x.name}? roll doesn't renew it any more.${x.not_after ? ` The certificate itself works until ${when(x.not_after)}.` : ""}`, { action: "Delete", danger: true }))) return;
    await run(`Delete ${x.name}`, () => send("DELETE", path), `${x.name} is deleted`);
  };
  const renew = () => void run(`Renew ${x.name}`, () => send("POST", `${path}/renew`), `The new ${x.name} is being made`);
  if (doing === "change") return <PublicForm project={project.id} editing={x} back={close} done={() => (close(), void again())} />;
  return (
    <>
      {failing && x.last_error && (
        <div className="sk-stopped">
          <p>
            {x.not_after ? `The one you have works until ${when(x.not_after)}. ` : ""}
            roll keeps trying by itself.{held_ ? ` You can ask again ${untilMs(x.renew_after!)}.` : ""}
          </p>
          {why && <p>{why.says}</p>}
          {!why && <Raw text={x.last_error} />}
        </div>
      )}
      {waits.map((r) => (
        <div className="sk-stopped" key={r.serial}>
          <p>
            {r.state === "held" ? `A key of it leaked ${agoMs(r.asked_at)}. Its certificate stays trusted until an admin revokes it.` : `A certificate of it isn't revoked yet. roll keeps asking ${authority(x.directory_url)}.`}
          </p>
          <p>
            Its serial number is <code>{r.serial}</code>.
          </p>
          {r.state !== "held" && r.last_error && <Raw text={r.last_error} />}
        </div>
      ))}
      {doing === "put" && <PutInSecrets room={room} what={{ sort: "web", id: x.id, name: x.name }} close={close} />}
      {typeof doing === "object" && <Revoke room={room} x={x} what={doing} path={path} renew={can.change && !held_ && !ordering(x) ? () => (close(), renew()) : undefined} close={close} done={async () => (close(), of.changed(), await again())} />}
      <div className="sk-facts">
        <Fact name="For">
          <b>{listed(x.domains)}</b>
        </Fact>
        <InSecrets of={of} id={x.id} />
        {x.not_after && (
          <Fact name="Ends">
            <b>{when(x.not_after)}</b>
          </Fact>
        )}
        {(x.renews_at || ordering(x)) && (
          <Fact name={ordering(x) ? "Now" : "Renews"}>
            <b>{ordering(x) ? `${authority(x.directory_url)} is making it` : when(x.renews_at!)}</b>
          </Fact>
        )}
        {x.renewals_asked > 0 && (
          <Fact name="Asked for this week">
            <b>{x.renewals_asked >= 3 ? "3 times, that's all it allows" : `${many(x.renewals_asked, "time")} of 3`}</b>
          </Fact>
        )}
        <Fact name="From">
          <b>{authority(x.directory_url)}</b>
        </Fact>
        <Fact name="DNS">
          <b>{x.rfc2136 ? `${x.rfc2136.server}, ${x.rfc2136.zone}` : `${dns.find(([d]) => d === x.dns_provider)![1]}${x.aws_role ? `, as ${x.aws_role}` : ""}`}</b>
        </Fact>
        {(x.revocations ?? []).filter((r) => r.state === "revoked").slice(0, 3).map((r) => (
          <Fact key={r.serial} name={`Revoked ${when(r.revoked_at ?? r.asked_at)}`}>
            <b>
              <code title={r.serial}>{r.serial.slice(0, 12)}</code>
              {reasonSays(r.reason) && `, ${reasonSays(r.reason)}`}
            </b>
          </Fact>
        ))}
        <Made x={x} />
      </div>
      {((failing && !can.change) || (holds && !can.manage)) && (
        <p className="sk-note">
          Only an admin can put it right. <AskAdmins />
        </p>
      )}
      {!doing && (
        <div className="sk-actions">
          {can.manage && leaked && (
            <button className="sk-button sk-outline" onClick={() => setDoing({ serial: leaked.serial === x.serial ? "current" : "previous", why: "keyCompromise" })}>
              Revoke the leaked one
            </button>
          )}
          {can.manage && x.serial && !taken && (
            <button className={leaked ? "sk-button" : "sk-button sk-outline"} onClick={() => setDoing("put")}>
              Put it in secrets
            </button>
          )}
          {can.change && x.serial && (
            <button className={taken && !leaked ? "sk-button sk-outline" : "sk-button"} disabled={busy || held_ || ordering(x)} title={held_ ? `Again ${untilMs(x.renew_after!)}` : undefined} onClick={renew}>
              {failing ? "Try again" : "Renew now"}
            </button>
          )}
          {can.manage && (
            <button className="sk-button" onClick={() => setDoing("change")}>
              Change it
            </button>
          )}
          {can.manage && x.serial && taken && (
            <button className="sk-button" onClick={() => setDoing("put")}>
              Put it in more secrets
            </button>
          )}
          {can.manage && x.serial && (
            <button className="sk-button" onClick={() => setDoing({ serial: "current", why: "unspecified" })}>
              Revoke
            </button>
          )}
          {can.manage && x.previous_serial && !(x.revocations ?? []).some((r) => r.serial === x.previous_serial) && (
            <button className="sk-button" onClick={() => setDoing({ serial: "previous", why: "superseded" })}>
              Revoke the one before
            </button>
          )}
          {can.manage && !taken && !of.half && !holds && (
            <button className="sk-button" data-danger disabled={busy} onClick={() => void remove()}>
              Delete
            </button>
          )}
        </div>
      )}
      {can.manage && (taken || holds) && !doing && <p className="sk-note">It can be deleted once {listed([taken && "no secret uses it", holds && "the leaked one is revoked"].filter((s) => !!s) as string[])}.</p>}
    </>
  );
}

type Revoking = { serial: "current" | "previous"; why: NonNullable<RevokePublicCert["reason"]> };
/** It can't be taken back, so it says first who has the certificate and what they do once it isn't trusted. */
function Revoke({ room: { of, project }, x, what, path, renew, close, done }: { room: Room; x: PublicCert; what: Revoking; path: string; renew?: () => void; close: () => void; done: () => Promise<void> }) {
  const [why, setWhy] = useState(what.why);
  const now = what.serial === "current";
  // Who has it is said of all of them or not at all.
  const those = of.half ? [] : fills(of.secrets, x.id);
  const services = useServices(project).value ?? [];
  const who = services.filter((s) => those.some((t) => readers([s], t.path, t.envs).length));
  // What's deployed since has the new one: only the others can still run with the one before.
  const old = now ? who : who.filter((s) => s.environments.some((e) => e.needs_deploy && those.some((t) => t.envs.includes(e.name))));
  const has = `${listed([...new Set(those.map((t) => t.key))])} ${those.length === 1 ? "has" : "have"} it`;
  const names = listed(old.map((s) => s.name));
  return (
    <CertForm
      back={close}
      say={`Revoke ${now ? "" : "the one before of "}${x.name}`}
      word="Revoke it"
      doing="Revoking it…"
      save={async () => {
        await send("POST", `${path}/revoke`, { serial: what.serial, reason: why } satisfies RevokePublicCert);
        showNotice({ text: now ? `${x.name} is revoked. The new one is being made` : `The one before of ${x.name} is revoked` });
        await done();
      }}
    >
      {() => (
        <>
          <p className="sk-warns">
            {now
              ? `${those.length ? `${has}${who.length ? `, and ${names} ${who.length === 1 ? "reads" : "read"} ${those.length === 1 ? "it" : "them"}` : ""}. ` : ""}Browsers stop trusting it, and that can't be undone. roll gets a new one, but ${who.length ? names : "whatever uses it"} ${who.length > 1 ? "go" : "goes"} on with this one until ${who.length > 1 ? "they have" : "it has"} the new one.`
              : `Whatever still runs with it isn't trusted any more, and that can't be undone.${old.length ? ` ${names} ${old.length === 1 ? "isn't" : "aren't"} deployed since the secrets changed, so deploy ${old.length === 1 ? "it" : "them"} first.` : ""}`}
          </p>
          {now && renew && (
            <p className="sk-warns">
              Renew it first, and then revoke the one before. Nothing stops then.{" "}
              <button type="button" className="sk-link" onClick={renew}>
                Renew it now
              </button>
            </p>
          )}
          <Ask label="Because">
            <Choose label="Because" value={why} options={reasons} onChange={setWhy} />
          </Ask>
        </>
      )}
    </CertForm>
  );
}
