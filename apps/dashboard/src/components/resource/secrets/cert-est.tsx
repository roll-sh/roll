import { useState } from "react";
import { ChevronRight } from "lucide-react";
import { Connecting } from "@/components/loading";
import { Switch } from "@/components/agents/ui/switch";
import { confirmAction } from "@/components/confirm-dialog";
import type { Ca, EstBinding, EstProxy, EstSettings, NewEstKey, NewEstProxyKey } from "@/lib/secrets-api";
import { send } from "@/lib/secrets-call";
import { AddButton, Choice, Line, Lines, Pick as Choose } from "../settings";
import { Unread } from "../values";
import { codesFile, daysOf, fromWrong, list, namesWrong, together } from "./certs";
import { Ask, CertForm, Copied, endWrong, numberWrong, saveFile, useDo, useFields, useOf, WorksFor } from "./certs-form";
import { Code } from "./connect";
import { pathOf } from "./data";
import { Input, Once } from "./let-in";
import type { Room } from "./several";
import { listed, many, when } from "./words";
import { useShownOnce } from "../here";

/** An authority as an EST server: a device has a name and a code, and gets a certificate for it. */
export function Est({ room, x }: { room: Room; x: Ca }) {
  const { can, project } = room;
  const at = `cas/${encodeURIComponent(x.id)}/est`;
  const base = `${pathOf(project.id)}/${at}`;
  const heard = useOf<EstSettings>(room, at);
  const { busy, run } = useDo(heard.again);
  const [adding, setAdding] = useState<"code" | "proxy">();
  const [made, setMade] = useShownOnce<NewEstKey | { saved: number; file: string }>("the new code");
  const [proxy, setProxy] = useShownOnce<NewEstProxyKey>("the proxy's secret");
  const [open, setOpen] = useState<string>();
  if (!heard.value) return heard.error ? <Unread what="its EST address" error={heard.error} again={heard.again} /> : <Connecting shape="lines" label="Reading its EST address" />;
  const s = heard.value;
  const change = (b: EstBinding, c: { renew_same_key?: boolean; proxied_only?: boolean }, done: string) => void run(`Change ${b.label || b.id}`, () => send("PATCH", `${base}/bindings/${encodeURIComponent(b.id)}`, c), done);
  const direct = async (b: EstBinding, on: boolean) => {
    if (!on && !(await confirmAction(`Let ${b.label || b.id} come straight to roll again? Its code is all the proof then. Whatever stands between your proxy and roll could pass a request on as a direct one.`, { action: "Let it", danger: false }))) return;
    change(b, { proxied_only: on }, on ? "Only through your proxy now" : "It can come straight to roll again");
  };
  const revoke = async (some: EstBinding[]) => {
    const left = some.filter((b) => !b.revoked_at);
    const name = some.length > 1 ? `${many(left.length, "code")} of ${some[0].label || "this batch"}` : some[0].label || some[0].id;
    if (!(await confirmAction(`Revoke ${name}? A device can't get or renew a certificate with ${some.length > 1 ? "them" : "it"} any more.`, { action: some.length > 1 ? "Revoke them" : "Revoke it", danger: false }))) return;
    const ok = await run(`Revoke ${name}`, async () => {
      for (const b of left) await send("DELETE", `${base}/bindings/${encodeURIComponent(b.id)}`);
    }, `${name} ${some.length > 1 ? "are" : "is"} revoked`);
    // Its code is worth nothing now.
    if (ok && made && "id" in made && some.some((b) => b.id === made.id)) setMade(undefined);
  };
  const removeProxy = async (p: EstProxy) => {
    if (!(await confirmAction(`Remove ${p.label || p.id}? What it passes on is refused from now on.`, { action: "Remove", danger: true }))) return;
    if ((await run(`Remove ${p.label || p.id}`, () => send("DELETE", `${base}/proxies/${encodeURIComponent(p.id)}`), `${p.label || p.id} is removed`)) && proxy?.id === p.id) setProxy(undefined);
  };
  const state = (b: EstBinding) => (b.revoked_at ? `Revoked ${when(b.revoked_at)}` : b.expires_at && b.expires_at <= Date.now() ? "Has ended" : b.max_uses === 1 ? (b.uses ? "Used" : b.expires_at ? `Until ${when(b.expires_at)}` : "Not used yet") : `Used ${b.uses}${b.max_uses ? ` of ${b.max_uses}` : " times"}`);
  const line = (b: EstBinding, inside?: boolean) => (
    <Line key={b.id}>
      <button className="sk-link sk-opens" data-inside={inside || undefined} aria-expanded={open === b.id} onClick={() => setOpen(open === b.id ? undefined : b.id)} title={b.id}>
        <ChevronRight />
        {(!inside && b.label) || b.id}
      </button>
      {!inside && (
        <span data-wide className="ls-less">
          {b.names ? listed(b.names) : ""}
        </span>
      )}
      <span className="ls-gap" />
      <span>{state(b)}</span>
      {can.manage && !b.revoked_at && (
        <button className="ls-button" data-quiet disabled={busy} onClick={() => void revoke([b])}>
          Revoke
        </button>
      )}
    </Line>
  );
  const more = (b: EstBinding) => (
    <div className="sk-facts" key={b.id + "+"}>
      <Copied name="Username" text={b.id} />
      {b.client_cert && (
        <div className="sk-fact">
          <span>Its own certificate</span>
          <b>
            {b.client_cert === "required" ? "Has to have one" : "Checked when it has one"}, from {listed(b.client_issuers ?? [])}
          </b>
        </div>
      )}
      {(
        [
          ["Keeps its key when it renews", b.renew_same_key, (on: boolean) => change(b, { renew_same_key: on }, on ? "It keeps its key now" : "It can come with a new key now")],
          ["Only through your proxy", b.proxied_only, (on: boolean) => void direct(b, on)],
        ] as const
      ).map(([name, on, set]) => (
        <div className="sk-fact" key={name}>
          <span>{name}</span>
          {can.manage && !b.revoked_at ? <Switch checked={on} disabled={busy} onCheckedChange={set} aria-label={name} /> : <b>{on ? "Yes" : "No"}</b>}
        </div>
      ))}
    </div>
  );
  return (
    <>
      <div className="sk-facts">
        <Copied name="Address" text={s.base} label="Copy its address" />
        <Copied name="For devices that only take a host" text={s.well_known} label="Copy its well-known address" />
      </div>
      {made && ("saved" in made ? <p className="sk-stopped">{`${many(made.saved, "code")} saved in ${made.file}. They aren't shown again. Delete the file once the devices have their certificates.`}</p> : <Shown made={made} close={() => setMade(undefined)} />)}
      {s.bindings.length > 0 && (
        <Lines>
          {together(s.bindings).flatMap((some) => {
            const [b] = some;
            if (some.length === 1) return [line(b), ...(open === b.id ? [more(b)] : [])];
            const left = some.filter((c) => !c.revoked_at);
            const mine = open === b.batch || some.some((c) => c.id === open);
            return [
              <Line key={b.batch}>
                <button className="sk-link sk-opens" aria-expanded={mine} onClick={() => setOpen(mine ? undefined : b.batch!)}>
                  <ChevronRight />
                  {b.label || "Codes"}
                </button>
                <span className="ls-less">{many(some.length, "code")}</span>
                <span className="ls-gap" />
                <span>{left.length ? `${some.filter((c) => c.uses).length} used` : "Revoked"}</span>
                {can.manage && left.length > 0 && (
                  <button className="ls-button" data-quiet disabled={busy} onClick={() => void revoke(some)}>
                    Revoke all
                  </button>
                )}
              </Line>,
              ...(mine ? some.flatMap((c) => [line(c, true), ...(open === c.id ? [more(c)] : [])]) : []),
            ];
          })}
        </Lines>
      )}
      {s.total > s.bindings.length && <p className="sk-note">{`The newest ${s.bindings.length} of ${s.total}`}</p>}
      {can.manage && (adding === "code" ? <NewCode base={base} x={x} close={() => setAdding(undefined)} done={(m) => (setAdding(undefined), setMade(m, "id" in m ? { name: `The code ${m.label || m.id}`, end: () => send("DELETE", `${base}/bindings/${encodeURIComponent(m.id)}`).then(heard.again) } : { name: `The batch of ${many(m.saved, "code")}`, unseen: `the file it's in, ${m.file},` }), void heard.again())} /> : <AddButton onClick={() => (setAdding("code"), setMade(undefined))}>New code</AddButton>)}
      <section className="sk-trusts">
        <h3>Your TLS proxies</h3>
        {proxy && (
          <>
            {proxy.secret && <Once copy={proxy.secret}>It signs each request with this. Put it there now, it isn't shown again.</Once>}
            <div className="sk-facts">
              <Copied name="Its id" text={proxy.id} />
              {proxy.proof_header && proxy.secret && <Copied name="Signature goes in" text={proxy.proof_header} />}
              <Copied name="Device's certificate goes in" text={proxy.cert_header} />
            </div>
          </>
        )}
        {s.proxies.length > 0 ? (
          <Lines>
            {s.proxies.map((p) => (
              <Line key={p.id} remove={can.manage && !busy ? () => void removeProxy(p) : undefined} label={`Remove ${p.label || p.id}`}>
                <b data-wide title={p.id}>
                  {p.label || p.id}
                </b>
                <span data-wide data-bad={p.too_wide?.length ? "" : undefined}>
                  {p.too_wide?.length ? `${listed(p.too_wide)} is more than one address, so it lets nobody in. Add it again with single ones` : p.proof === "hmac" ? "Signs with its secret" : `From ${listed(p.addresses ?? [])}`}
                </span>
                <span className="ls-gap" />
                <span className="ls-less">{p.header === "xfcc" ? "Envoy's header" : "nginx's header"}</span>
              </Line>
            ))}
          </Lines>
        ) : (
          <p className="sk-note">One is only needed when it checks the devices' own certificates before roll does.</p>
        )}
        {can.manage && (adding === "proxy" ? <NewProxy base={base} x={x} close={() => setAdding(undefined)} done={(p) => (setAdding(undefined), setProxy(p, { name: `The proxy ${p.label || p.id}`, unseen: "its secret", end: () => send("DELETE", `${base}/proxies/${encodeURIComponent(p.id)}`).then(heard.again) }), void heard.again())} /> : <AddButton onClick={() => (setAdding("proxy"), setProxy(undefined))}>Add a proxy</AddButton>)}
      </section>
    </>
  );
}

function Shown({ made, close }: { made: NewEstKey; close: () => void }) {
  return (
    <section className="sk-trusts">
      <Once copy={made.password}>Its code isn't shown again. Copy it now, it's the password for this username.</Once>
      <div className="sk-facts">
        <Copied name="Username" text={made.username} />
      </div>
      <h3>A device without EST can ask with curl</h3>
      <Code>{`curl --user ${made.username} \\\n  -H 'Content-Type: application/pkcs10' --data-binary @request.b64 \\\n  ${made.base}/simpleenroll`}</Code>
      <button className="sk-button sk-outline" onClick={close}>
        Done
      </button>
    </section>
  );
}

function NewCode({ base, x, close, done }: { base: string; x: Ca; close: () => void; done: (m: NewEstKey | { saved: number; file: string }) => void }) {
  const { v, set } = useFields({ label: "", names: "", works: "never", days: "", how: "once" as string, uses: "", count: "", key: "same" as string, cert: "no" as string, issuer: "", via: "any" as string });
  const names = v.names.trim() ? namesWrong(v.names) : undefined;
  const wrong = { names, uses: v.how === "times" ? (v.uses.trim() ? numberWrong(v.uses, 2, 100000) : "Say how many") : undefined, count: v.how === "many" ? (v.count.trim() ? numberWrong(v.count, 1, 1000) : "Say how many") : undefined, days: endWrong(v.works, v.days) };
  const days = daysOf(v.works, v.days);
  const rare = { issuer: v.cert !== "no" && !v.issuer.includes("BEGIN CERTIFICATE") ? "It starts with -----BEGIN CERTIFICATE-----" : undefined };
  const save = async () => {
    const body = {
      ...(v.label.trim() && { label: v.label.trim() }),
      ...(v.names.trim() && { names: list(v.names.toLowerCase()) }),
      ...(days && { days }),
      renew_same_key: v.key === "same",
      ...(v.via === "proxy" && { proxied_only: true }),
      ...(v.cert !== "no" && { client_cert: v.cert, client_issuer: v.issuer.trim() }),
    };
    if (v.how !== "many") return done(await send<NewEstKey>("POST", `${base}/bindings`, { ...body, ...(v.how === "times" && { max_uses: +v.uses }), ...(v.how === "ever" && { reusable: true }) }));
    // Straight into a file: this page never has them.
    const keys = await send<NewEstKey[]>("POST", `${base}/bindings`, { ...body, count: +v.count });
    const file = `est-${x.name}-${keys[0]?.batch ?? "codes"}.csv`;
    saveFile(file, codesFile(keys));
    done({ saved: keys.length, file });
  };
  return (
    <CertForm
      back={close}
      say={`Make a code for ${x.name}`}
      word={v.how === "many" ? "Make and save them" : "Make it"}
      doing="Making it…"
      wrong={Object.values(wrong).some(Boolean)}
      rareWrong={Object.values(rare).some(Boolean)}
      save={save}
      rare={(tried) => (
        <>
          <Ask label="When it renews" hint={v.key === "same" ? "That proves it's the same device" : "Then its code is all the proof"}>
            <Choice label="When it renews" value={v.key} options={[["same", "It keeps its key"], ["new", "A new key is fine"]]} onChange={set("key")} />
          </Ask>
          <Ask label="Comes" >
            <Choice label="Comes" value={v.via} options={[["any", "Straight or by proxy"], ["proxy", "Only by your proxy"]]} onChange={set("via")} />
          </Ask>
          <Ask label="Its own certificate" hint={v.cert === "no" ? undefined : "From its maker, passed on by your TLS proxy"}>
            <Choice label="Its own certificate" value={v.cert} options={[["no", "Not checked"], ["optional", "If it has one"], ["required", "Has to have one"]]} onChange={set("cert")} />
          </Ask>
          {v.cert !== "no" && <Input field={{ id: "issuer", label: "Its maker's", placeholder: "-----BEGIN CERTIFICATE-----", lines: true }} value={v.issuer} set={set("issuer")} shown={tried ? rare.issuer : undefined} />}
        </>
      )}
    >
      {(tried) => (
        <>
          <Input field={{ id: "label", label: "For", placeholder: "floor-3" }} value={v.label} set={set("label")} auto />
          <Input field={{ id: "names", label: "Only for names", placeholder: `Every name under ${listed(x.domains)}` }} value={v.names} set={set("names")} shown={tried ? names : undefined} />
          <Ask label="Good for" hint={v.how === "many" ? "One use each, saved in a file and never shown" : undefined}>
            <Choose label="Good for" value={v.how} options={[["once", "One device"], ["times", "Several devices"], ["ever", "Any number"], ["many", "Many codes at once"]]} onChange={set("how")} />
          </Ask>
          {v.how === "times" && <Input field={{ id: "uses", label: "Devices", placeholder: "10" }} value={v.uses} set={set("uses")} auto shown={tried ? wrong.uses : undefined} />}
          {v.how === "many" && <Input field={{ id: "count", label: "Codes", placeholder: "100" }} value={v.count} set={set("count")} auto shown={tried ? wrong.count : undefined} />}
          <WorksFor works={v.works} days={v.days} set={set} tried={tried} />
        </>
      )}
    </CertForm>
  );
}

function NewProxy({ base, x, close, done }: { base: string; x: Ca; close: () => void; done: (p: NewEstProxyKey) => void }) {
  const { v, set } = useFields({ label: "", proof: "hmac" as string, header: "pem" as string, from: "" });
  const from = v.proof === "address" ? (list(v.from).length ? (/\//.test(v.from) ? "Single addresses, not a range" : fromWrong(v.from)) : "Say which") : undefined;
  return (
    <CertForm back={close} say={`Add a proxy to ${x.name}`} word="Add it" doing="Adding it…" wrong={from} save={async () => done(await send<NewEstProxyKey>("POST", `${base}/proxies`, { ...(v.label.trim() && { label: v.label.trim() }), proof: v.proof, header: v.header, ...(v.proof === "address" && { addresses: list(v.from) }) }))}>
      {(tried) => (
        <>
          <Input field={{ id: "label", label: "Name", placeholder: "edge-nginx" }} value={v.label} set={set("label")} auto />
          <Ask label="roll knows it by" hint={v.proof === "address" ? "Only where nothing stands between it and roll" : undefined}>
            <Choice label="roll knows it by" value={v.proof} options={[["hmac", "A signature"], ["address", "Its address"]]} onChange={set("proof")} />
          </Ask>
          {v.proof === "address" && <Input field={{ id: "from", label: "Addresses", placeholder: "10.0.4.7" }} value={v.from} set={set("from")} shown={tried ? from : undefined} />}
          <Ask label="It sends them like">
            <Choice label="It sends them like" value={v.header} options={[["pem", "nginx"], ["xfcc", "Envoy"]]} onChange={set("header")} />
          </Ask>
        </>
      )}
    </CertForm>
  );
}
