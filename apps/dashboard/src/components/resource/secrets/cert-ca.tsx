import { useDeferredValue, useState } from "react";
import { Connecting } from "@/components/loading";
import { confirmAction } from "@/components/confirm-dialog";
import type { Ca, CaCertificate, CaRevokeReason, SignedCertificate } from "@/lib/secrets-api";
import { send } from "@/lib/secrets-call";
import { unlessHeld } from "@/lib/held-key";
import { ROLL_API } from "@/lib/roll-api";
import { usePageAddress } from "../address";
import { Choice, Line, Lines, Pick as Choose } from "../settings";
import { Fact, Fold, Unread } from "../values";
import { Acme } from "./cert-acme";
import { Est } from "./cert-est";
import { PutInSecrets } from "./cert-put";
import { calledAfter, domainWrong, ends, fills, list, nameWrong, reasonSays, signedFor } from "./certs";
import { Ask, CertForm, Copied, InSecrets, Made, marks, numberWrong, OnlyIn, useDo, useFields, useOf, type Of } from "./certs-form";
import { Code } from "./connect";
import { pathOf } from "./data";
import { Input } from "./let-in";
import type { Room } from "./several";
import { Find } from "./syncs-place";
import { useWho } from "./who";
import { first, listed, many, upper, when } from "./words";

export function CaForm({ room: { of, project }, back, done }: { room: Room; back: () => void; done: (id: string) => void }) {
  const { v, set } = useFields({ domains: "", by: "roll", name: "", days: "", ip: "no" });
  const [envs, setEnvs] = useState<string[]>([]);
  const name = v.name.trim() || calledAfter(v.domains, "internal");
  const domains = list(v.domains.toLowerCase()).length ? domainWrong(v.domains) : "Say which";
  const days = numberWrong(v.days, 1, 397);
  const save = async () => {
    const made = await send<Ca>("POST", `${pathOf(project.id)}/cas`, { name, domains: list(v.domains.toLowerCase()), ...(v.ip === "yes" && { allow_ip: true }), ...(v.days.trim() && { max_days: +v.days }), ...(envs.length && { environments: envs }), ...(v.by === "root" && { intermediate: true }) });
    done(made.id);
  };
  return (
    <CertForm
      head={{ mark: marks.ca, title: "Your own certificate authority", does: "It signs certificates for your services and devices. roll keeps its key and never gives it out" }}
      back={back}
      say={`Add ${name}`}
      word="Make it"
      doing="Making it…"
      wrong={domains}
      rareWrong={nameWrong(name) || days}
      save={save}
      rare={(tried) => (
        <>
          <Input field={{ id: "name", label: "Name", placeholder: name }} value={v.name} set={set("name")} shown={tried ? nameWrong(name) : undefined} />
          <Input field={{ id: "days", label: "Days at most", placeholder: "90", hint: "How long a certificate it signs can last" }} value={v.days} set={set("days")} shown={tried ? days : undefined} />
          <Ask label="IP addresses">
            <Choice label="IP addresses" value={v.ip} options={[["no", "Only names"], ["yes", "Addresses too"]]} onChange={set("ip")} />
          </Ask>
          <OnlyIn of={of} on={envs} set={setEnvs} />
        </>
      )}
    >
      {(tried) => (
        <>
          <Input field={{ id: "domains", label: "Signs under", placeholder: "svc.internal", hint: "Names under these, and nothing else" }} value={v.domains} set={set("domains")} auto shown={tried ? domains : undefined} />
          <Ask label="Trusted through" hint={v.by === "root" ? "Your root signs it once. Until then it signs nothing" : "Your services trust this one's certificate"}>
            <Choice label="Trusted through" value={v.by} options={[["roll", "Itself"], ["root", "A root you have"]]} onChange={set("by")} />
          </Ask>
        </>
      )}
    </CertForm>
  );
}

type Doing = "put" | "sign" | "renew" | "chain";
export function CaOpened({ room, x, again }: Of<Ca>) {
  const { of, project, can } = room;
  const { busy, run } = useDo(async () => (of.changed(), await again()));
  const [doing, setDoing] = useState<Doing>();
  const close = () => setDoing(undefined);
  const path = `cas/${encodeURIComponent(x.id)}`;
  const at = `${pathOf(project.id)}/${path}`;
  const taken = fills(of.secrets, x.id).length > 0;
  const pending = x.status === "pending";
  const signs = !pending && (x.environments ? of.mine.some((e) => x.environments!.includes(e.slug)) : can.change);
  const nameOf = (slug: string) => of.envs.find((e) => e.slug === slug)?.name ?? slug;
  const remove = async () => {
    if (!(await confirmAction(`Delete ${x.name}? Its key is gone for good, so it never signs again. What it signed works until it ends.`, { action: "Delete", danger: true, word: x.name }))) return;
    await run(`Delete ${x.name}`, () => send("DELETE", at), `${x.name} is deleted`);
  };
  return (
    <>
      {pending && (
        <section className="sk-trusts">
          <h3>1. Your root signs this request, as an authority for {listed(x.domains)}</h3>
          {x.csr && <Code>{x.csr.trim()}</Code>}
          <h3>2. What it signed goes here</h3>
          {can.manage ? <Install at={at} x={x} done={again} /> : <p className="sk-note">Only an admin can put it in.</p>}
        </section>
      )}
      {x.unconstrained && <p className="sk-stopped">Its certificate doesn't say which names it may sign. Only your root and roll keep it to {listed(x.domains)}.</p>}
      {doing === "put" && <PutInSecrets room={room} what={{ sort: "ca", id: x.id, name: x.name, environments: x.environments, domains: x.domains, most: x.max_days }} close={close} />}
      {doing === "sign" && <Sign room={room} x={x} at={at} close={close} />}
      {doing === "chain" && <Install at={at} x={x} done={async () => (close(), await again())} close={close} />}
      {doing === "renew" && <Renew at={at} x={x} done={async () => (close(), await again())} close={close} />}
      <div className="sk-facts">
        <Fact name="Signs under">
          <b>
            {listed(x.domains)}
            {x.allow_ip && ", and IP addresses"}
          </b>
        </Fact>
        <InSecrets of={of} id={x.id} />
        <Fact name="Trusted through">
          <b>{x.intermediate ? "Your own root" : "Itself"}</b>
        </Fact>
        <Fact name="A certificate lasts">
          <b>{many(x.max_days, "day")} at most</b>
        </Fact>
        {x.environments && (
          <Fact name="Only in">
            <b>{listed(x.environments.map(nameOf))}</b>
          </Fact>
        )}
        {x.generation > 1 && (
          <Fact name="Its key">
            <b>Number {x.generation}</b>
          </Fact>
        )}
        <Made x={x} />
      </div>
      {!pending && !doing && (
        <div className="sk-actions sk-over">
          {can.manage && (
            <button className="sk-button sk-outline" onClick={() => setDoing("put")}>
              {taken ? "Put it in more secrets" : "Put it in secrets"}
            </button>
          )}
          {signs && (
            <button className="sk-button" onClick={() => setDoing("sign")}>
              Sign a request
            </button>
          )}
          {can.manage && (
            <button className="sk-button" onClick={() => setDoing(x.intermediate ? "chain" : "renew")}>
              {x.intermediate ? "New certificate from your root" : "Renew it"}
            </button>
          )}
          {can.manage && !taken && !of.half && (
            <button className="sk-button" data-danger disabled={busy} onClick={() => void remove()}>
              Delete
            </button>
          )}
        </div>
      )}
      {pending && can.manage && (
        <div className="sk-actions">
          <button className="sk-button" data-danger disabled={busy} onClick={() => void remove()}>
            Delete
          </button>
        </div>
      )}
      {!pending && (
        <div className="sk-folds">
          <Fold title="What trusts it needs this" says="Its certificate">
            <Code>{(x.ca_chain ?? x.certificate).trim()}</Code>
            {x.previous?.map((p) => (
              <div key={p.generation} className="sk-trusts">
                <h3>
                  For what still trusts key {p.generation}, until {when(p.not_after)}
                </h3>
                {x.cross_signed && p === x.previous![0] && <Code>{x.cross_signed.trim()}</Code>}
                <Fold title={`The certificate of key ${p.generation}`}>
                  <Code>{p.certificate.trim()}</Code>
                  {p.cross_signed && <Code>{p.cross_signed.trim()}</Code>}
                </Fold>
              </div>
            ))}
            <div className="sk-facts">
              <Copied name="Revoked ones" text={`${ROLL_API}/v1/secrets/crl/${x.id}`} label="Copy the address of its list" />
              <Copied name="OCSP" text={`${ROLL_API}/v1/secrets/ocsp/${x.id}`} label="Copy the address that answers for one" />
            </div>
          </Fold>
          <Fold title="What it signed">
            <Signed room={room} x={x} />
          </Fold>
          <Fold title="cert-manager, certbot and Caddy" says="ACME">
            <Acme room={room} x={x} />
          </Fold>
          <Fold title="Routers, printers and other devices" says="EST">
            <Est room={room} x={x} />
          </Fold>
        </div>
      )}
      {can.manage && taken && !doing && <p className="sk-note">It can be deleted once no secret uses it.</p>}
    </>
  );
}

/** What the root signed. It has to be for this one's key and to keep it to its domains, or somebody says it's meant. */
function Install({ at, x, done, close }: { at: string; x: Ca; done: () => Promise<void>; close?: () => void }) {
  const { v, set } = useFields({ certificate: "", chain: "" });
  const [open, setOpen] = useState(false);
  const { go } = usePageAddress();
  const wrong = v.certificate.includes("BEGIN CERTIFICATE") ? undefined : "It starts with -----BEGIN CERTIFICATE-----";
  return (
    <CertForm
      back={close ?? (() => go({ item: null }, true))}
      say={`Put in ${x.name}'s certificate`}
      word="Put it in"
      doing="Checking it…"
      wrong={wrong}
      save={async () => {
        await send("PUT", `${at}/chain`, { certificate: v.certificate.trim(), ...(v.chain.trim() && { chain: v.chain.trim() }), ...(open && { unconstrained: true }) });
        await done();
      }}
    >
      {(tried) => (
        <>
          <Input field={{ id: "certificate", label: "Certificate", placeholder: "-----BEGIN CERTIFICATE-----", lines: true }} value={v.certificate} set={set("certificate")} auto={!!close} shown={tried ? wrong : undefined} />
          <Input field={{ id: "chain", label: "Up to the root", placeholder: "What's between, and the root itself", hint: "Nothing, when the root signed it itself", lines: true }} value={v.chain} set={set("chain")} />
          <Ask label="Names" hint={open ? `Only your root and roll keep it to ${listed(x.domains)} then` : `It has to say it's only for ${listed(x.domains)}`}>
            <Choice label="Names" value={open ? "any" : "own"} options={[["own", "Limited in it"], ["any", "Not limited, on purpose"]]} onChange={(o) => setOpen(o === "any")} />
          </Ask>
        </>
      )}
    </CertForm>
  );
}

function Renew({ at, x, done, close }: { at: string; x: Ca; done: () => Promise<void>; close: () => void }) {
  const { v, set } = useFields({ days: "3650", key: "same" });
  const wrong = v.days.trim() ? numberWrong(v.days, 1, 3650) : "Say how long";
  const other = v.key === "new";
  return (
    <CertForm
      back={close}
      say={`Renew ${x.name}`}
      word="Renew it"
      doing="Renewing it…"
      wrong={wrong}
      save={async () => {
        await send("POST", `${at}/renew`, { days: +v.days, ...(other && { rekey: true }) });
        await done();
      }}
      note={other ? "Give your services the new certificate. Both work with each other until the old one ends" : "What it signed stays good. Your services need the new certificate before the old one ends"}
    >
      {(tried) => (
        <>
          <Ask label="With">
            <Choice label="With" value={v.key} options={[["same", "The same key"], ["new", "A new key"]]} onChange={set("key")} />
          </Ask>
          <Input field={{ id: "days", label: "Lasts days", placeholder: "3650" }} value={v.days} set={set("days")} shown={tried ? wrong : undefined} />
        </>
      )}
    </CertForm>
  );
}

/** A request made elsewhere: the private key stays where it is. */
function Sign({ room: { of, can }, x, at, close }: { room: Room; x: Ca; at: string; close: () => void }) {
  const may = of.mine.filter((e) => x.environments?.includes(e.slug));
  const { v, set } = useFields({ csr: "", days: String(Math.min(30, x.max_days)), env: may[0]?.slug ?? "" });
  const [made, setMade] = useState<SignedCertificate>();
  const csr = v.csr.includes("BEGIN CERTIFICATE REQUEST") ? undefined : /PRIVATE KEY/.test(v.csr) ? "That's a private key. It stays where it is, only the request goes here" : "It starts with -----BEGIN CERTIFICATE REQUEST-----";
  const days = v.days.trim() ? numberWrong(v.days, 1, x.max_days) : "Say how long";
  if (made)
    return (
      <section className="sk-trusts">
        <h3>
          For {listed(made.names)}, until {when(made.not_after)}
        </h3>
        <Code>{made.certificate.trim()}</Code>
        <div className="sk-facts">
          <Copied name="Its number" text={made.serial} />
        </div>
        <div className="sk-actions">
          <button className="sk-button sk-outline" onClick={() => (setMade(undefined), set("csr")(""))}>
            Sign another
          </button>
          <button className="sk-button" onClick={close}>
            Done
          </button>
        </div>
      </section>
    );
  return (
    <CertForm
      back={close}
      say={`Sign it with ${x.name}`}
      word="Sign it"
      doing="Signing it…"
      wrong={csr || days}
      save={async () => setMade(await send<SignedCertificate>("POST", `${at}/sign`, { csr: v.csr.trim(), days: +v.days, ...(!can.change && v.env && { environment: v.env }) }))}
    >
      {(tried) => (
        <>
          <Input field={{ id: "csr", label: "Request", placeholder: "-----BEGIN CERTIFICATE REQUEST-----", hint: `Its names have to be under ${listed(x.domains)}`, lines: true }} value={v.csr} set={set("csr")} auto shown={tried ? csr : undefined} />
          <Input field={{ id: "days", label: "Lasts days", placeholder: "30" }} value={v.days} set={set("days")} shown={tried ? days : undefined} />
          {!can.change && may.length > 1 && (
            <Ask label="For">
              <Choose label="For" value={v.env} options={may.map((e) => [e.slug, e.name] as const)} onChange={set("env")} />
            </Ask>
          )}
        </>
      )}
    </CertForm>
  );
}

const why: readonly (readonly [CaRevokeReason | "", string])[] = [["", "No reason given"], ["keyCompromise", "Its key got out"], ["superseded", "There's a new one"], ["affiliationChanged", "It's somebody else's now"], ["cessationOfOperation", "It isn't used any more"], ["caCompromise", "The authority's key got out"]];
/** What's still good of what it signed, and what was taken back. */
function Signed({ room, x }: { room: Room; x: Ca }) {
  const heard = useOf<CaCertificate[]>(room, `cas/${encodeURIComponent(x.id)}/certificates`);
  const who = useWho();
  const { busy, run } = useDo(heard.again);
  const [query, setQuery] = useState("");
  const typed = useDeferredValue(query).toLowerCase();
  const [asking, ask] = useState("");
  const [reason, setReason] = useState<CaRevokeReason | "">("");
  const [all, setAll] = useState(false);
  if (!heard.value) return heard.error ? <Unread what="what it signed" error={heard.error} again={heard.again} /> : <Connecting shape="lines" label="Reading what it signed" />;
  if (!heard.value.length) return <p className="sk-note">Nothing that's still good</p>;
  const found = heard.value.filter((c) => `${c.names.join(" ")} ${c.serial} ${signedFor(c)}`.toLowerCase().includes(typed));
  const shown = all || typed ? found : found.slice(0, 12);
  const revoke = async (c: CaCertificate) => {
    const ok = await run(`Revoke the certificate for ${listed(c.names)}`, () => send("POST", `${pathOf(room.project.id)}/cas/${encodeURIComponent(x.id)}/revoke`, { serial: c.serial, ...(reason && { reason }) }), `The certificate for ${listed(c.names)} is revoked`);
    if (ok) ask("");
  };
  return (
    <>
      {heard.value.length > 12 && <Find value={query} set={setQuery} label="Find what it signed" />}
      <Lines>
        {shown.map((c) => (
          <Line key={c.serial}>
            <b data-wide title={`${listed(c.names)}, number ${c.serial}`}>
              {listed(c.names)}
            </b>
            <span className="ls-less">{["acme", "est"].includes(c.source) ? signedFor(c) : `${signedFor(c)}, ${first(who(c.issued_by)).replace(/^You$/, "you")}`}</span>
            <span className="ls-gap" />
            {c.revoked_at ? (
              <span>
                Revoked {when(c.revoked_at)}
                {reasonSays(c.reason) && <span className="sk-why">, {reasonSays(c.reason)}</span>}
              </span>
            ) : asking === c.serial ? (
              <>
                <Choose label="Because" value={reason} options={why} onChange={setReason} plain />
                <button className="ls-button" disabled={busy} onClick={() => void revoke(c)}>
                  Revoke it
                </button>
                <button className="ls-button" data-quiet autoFocus onKeyDown={unlessHeld} onClick={() => ask("")}>
                  Cancel
                </button>
              </>
            ) : (
              <>
                <span>{upper(ends(c))}</span>
                {room.can.change && (
                  <button className="ls-button" data-quiet onClick={() => (ask(c.serial), setReason(""))}>
                    Revoke
                  </button>
                )}
              </>
            )}
          </Line>
        ))}
      </Lines>
      {typed && !found.length && <p className="sk-note">Nothing by that name</p>}
      {shown.length < found.length && (
        <button className="sk-button" onClick={() => setAll(true)}>
          {found.length - shown.length} more
        </button>
      )}
    </>
  );
}
