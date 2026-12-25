import { useDeferredValue, useState } from "react";
import { Connecting } from "@/components/loading";
import { Switch } from "@/components/agents/ui/switch";
import { confirmAction } from "@/components/confirm-dialog";
import { useKnown } from "@/lib/known";
import type { AcmeBinding, AcmeChange, AcmeDevice, AcmeDevicePage, AcmeDevicesAdded, AcmeDevicesRemoved, AcmeSettings, Ca, DeviceAttest, NewAcmeDevice, NewAcmeKey } from "@/lib/secrets-api";
import { send } from "@/lib/secrets-call";
import { showNotice } from "@/lib/notice";
import { agoMs } from "@/lib/time";
import { AddButton, Choice, Line, Lines } from "../settings";
import { Fact, Unread } from "../values";
import { daysOf, devicesOf, list, namesWrong, onList, type DeviceChange } from "./certs";
import { CertForm, Copied, endWrong, useDo, useFields, useOf, WorksFor } from "./certs-form";
import { Code } from "./connect";
import { pathOf, read } from "./data";
import { Input, Once } from "./let-in";
import type { Room } from "./several";
import { Find } from "./syncs-place";
import { listed, many, upper, when } from "./words";
import { useShownOnce } from "../here";

const proofs = { "http-01": "a file on its web server", "dns-01": "a DNS record", "tls-alpn-01": "its TLS port" };
/** An authority as an ACME server: who has a key for it, and how names are proven. */
export function Acme({ room, x }: { room: Room; x: Ca }) {
  const { can, project } = room;
  const at = `cas/${encodeURIComponent(x.id)}/acme`;
  const base = `${pathOf(project.id)}/${at}`;
  const heard = useOf<AcmeSettings>(room, at);
  const { busy, run } = useDo(heard.again);
  const [adding, setAdding] = useState(false);
  const [made, setMade] = useShownOnce<NewAcmeKey>("the new key");
  if (!heard.value) return heard.error ? <Unread what="its ACME address" error={heard.error} again={heard.again} /> : <Connecting shape="lines" label="Reading its ACME address" />;
  const s = heard.value;
  const attest = s.device_attest;
  const devices = attest.apple || attest.android;
  const change = (c: AcmeChange | (() => Promise<AcmeChange>), done: string) => void run(`Change how ${x.name} proves names`, async () => send("PATCH", base, typeof c === "function" ? await c() : c), done);
  const certify = (d: Partial<DeviceAttest>, done: string) =>
    change(async () => {
      // They're saved together, so as they are now: somebody else may have turned another one since.
      const next = { ...(await send<AcmeSettings>("GET", base)).device_attest, ...d };
      // The server takes these two only with what they're about.
      return { device_attest: { ...next, require_strongbox: next.android && next.require_strongbox, no_binding: (next.apple || next.android) && next.no_binding } };
    }, done);
  const trust = async (on: boolean) => {
    if (on && !(await confirmAction(`Take names without proof? Whoever has one of ${x.name}'s keys gets a certificate for every name that key is for.`, { action: "Take them", danger: false }))) return;
    change({ pre_authorize: on }, on ? "A key is enough now" : "Names are proven again");
  };
  const revoke = async (b: AcmeBinding) => {
    if (!(await confirmAction(`Revoke ${b.label || b.id}? ${b.accounts ? `${many(b.accounts, "client")} can't get or renew certificates with it any more.` : "Nobody has used it."}`, { action: "Revoke it", danger: false }))) return;
    if ((await run(`Revoke ${b.label || b.id}`, () => send("DELETE", `${base}/eab/${encodeURIComponent(b.id)}`), `${b.label || b.id} is revoked`)) && made?.id === b.id) setMade(undefined);
  };
  const flag = (name: string, on: boolean, set: (on: boolean) => void) => (
    <Fact key={name} name={name}>
      {can.manage ? <Switch checked={on} disabled={busy} onCheckedChange={set} aria-label={name} /> : <b>{on ? "Yes" : "No"}</b>}
    </Fact>
  );
  return (
    <>
      <div className="sk-facts">
        <Copied name="Address" text={s.directory} label="Copy its address" />
        {flag("A key is enough, names aren't proven", s.pre_authorize, (on) => void trust(on))}
        {!s.pre_authorize && (
          <Fact name="A name is proven by">
            <b>{s.challenges.length ? upper(s.challenges.map((c) => proofs[c]).join(", or ")) : "Nothing this server can check"}</b>
          </Fact>
        )}
        {flag("Apple devices, by serial number", attest.apple, (on) => certify({ apple: on }, on ? "Apple devices can get one" : "Apple devices can't get one any more"))}
        {flag("Android devices, by serial number", attest.android, (on) => certify({ android: on }, on ? "Android devices can get one" : "Android devices can't get one any more"))}
        {attest.android && flag("Only with a StrongBox chip", attest.require_strongbox, (on) => certify({ require_strongbox: on }, on ? "Only with StrongBox now" : "Any secure chip is enough now"))}
        {devices && flag("Listed devices need no key", attest.no_binding, (on) => certify({ no_binding: on }, on ? "Devices on the list need no key now" : "Every device needs a key now"))}
      </div>
      {!s.pre_authorize && !s.challenges.length && <p className="sk-stopped">This server can't check a name, so nobody gets a certificate this way until a key is enough.</p>}
      {made && <Shown made={made} ca={x.name} close={() => setMade(undefined)} />}
      {s.bindings.length > 0 && (
        <Lines>
          {s.bindings.map((b) => (
            <Line key={b.id}>
              <b data-wide title={b.id}>
                {b.label || b.id}
              </b>
              <span data-wide className="ls-less">
                {b.names ? listed(b.names) : "Every name it signs"}
              </span>
              <span className="ls-gap" />
              <span>{b.revoked_at ? `Revoked ${when(b.revoked_at)}` : b.expires_at && b.expires_at <= Date.now() ? "Has ended" : b.used_at ? `Used ${agoMs(b.used_at)}` : b.expires_at ? `Until ${when(b.expires_at)}` : "Never used"}</span>
              {can.manage && !b.revoked_at && (
                <button className="ls-button" data-quiet disabled={busy} onClick={() => void revoke(b)}>
                  Revoke
                </button>
              )}
            </Line>
          ))}
        </Lines>
      )}
      {can.manage && !made && (adding ? <NewKey base={base} x={x} close={() => setAdding(false)} done={(k) => (setAdding(false), setMade(k, { name: `The key ${k.label || k.id}`, end: () => send("DELETE", `${base}/eab/${encodeURIComponent(k.id)}`).then(heard.again) }), void heard.again())} /> : <AddButton onClick={() => setAdding(true)}>New key</AddButton>)}
      {devices && can.manage && <Devices base={`${base}/devices`} x={x} total={s.devices} changed={heard.again} />}
    </>
  );
}

function NewKey({ base, x, close, done }: { base: string; x: Ca; close: () => void; done: (k: NewAcmeKey) => void }) {
  const { v, set } = useFields({ label: "", names: "", works: "never", days: "" });
  const names = v.names.trim() ? namesWrong(v.names) : undefined;
  const days = daysOf(v.works, v.days);
  return (
    <CertForm back={close} say={`Make a key for ${x.name}`} word="Make it" doing="Making it…" wrong={names || endWrong(v.works, v.days)} save={async () => done(await send<NewAcmeKey>("POST", `${base}/eab`, { ...(v.label.trim() && { label: v.label.trim() }), ...(v.names.trim() && { names: list(v.names.toLowerCase()) }), ...(days && { days }) }))}>
      {(tried) => (
        <>
          <Input field={{ id: "label", label: "For", placeholder: "cluster-a" }} value={v.label} set={set("label")} auto />
          <Input field={{ id: "names", label: "Only for names", placeholder: `Every name under ${listed(x.domains)}` }} value={v.names} set={set("names")} shown={tried ? names : undefined} />
          <WorksFor works={v.works} days={v.days} set={set} tried={tried} />
        </>
      )}
    </CertForm>
  );
}

const issuer = (ca: string, k: NewAcmeKey) => `kubectl -n cert-manager create secret generic roll-${ca}-eab \\
  --from-literal secret=THE_KEY

kubectl apply -f - <<'YAML'
apiVersion: cert-manager.io/v1
kind: ClusterIssuer
metadata:
  name: roll-${ca}
spec:
  acme:
    server: ${k.directory}
    privateKeySecretRef:
      name: roll-${ca}-acme-account
    externalAccountBinding:
      keyID: ${k.key_id}
      keySecretRef:
        name: roll-${ca}-eab
        key: secret
    solvers:
      - http01:
          ingress:
            ingressClassName: nginx
YAML`;
const certbot = (ca: Ca | undefined, k: NewAcmeKey) => `certbot certonly --standalone \\
  --server ${k.directory} \\
  --eab-kid ${k.key_id} --eab-hmac-key THE_KEY \\
  -d api.${k.names?.[0]?.replace(/^\*\./, "") ?? ca?.domains[0] ?? "svc.internal"}`;
const caddy = (k: NewAcmeKey) => `{
  acme_ca ${k.directory}
  acme_eab {
    key_id ${k.key_id}
    mac_key THE_KEY
  }
}`;
function Shown({ made, ca, close }: { made: NewAcmeKey; ca: string; close: () => void }) {
  const [at, setAt] = useState<"cert-manager" | "certbot" | "Caddy">("cert-manager");
  return (
    <section className="sk-trusts">
      <Once copy={made.hmac_key}>Its key isn't shown again. Copy it now, and put it where THE_KEY stands.</Once>
      <Choice label="Used by" value={at} options={(["cert-manager", "certbot", "Caddy"] as const).map((x) => [x, x] as const)} onChange={setAt} />
      <Code>{at === "certbot" ? certbot(undefined, made) : at === "Caddy" ? caddy(made) : issuer(ca, made)}</Code>
      <div className="sk-facts">
        <Copied name="Key ID" text={made.key_id} label="Copy the key's id" />
      </div>
      <button className="sk-button sk-outline" onClick={close}>
        Done
      </button>
    </section>
  );
}

const PAGE = 50;
/** Which of these are on the list: asked one by one, or the whole list where that's fewer questions. */
async function whichAreThere(base: string, lines: readonly NewAcmeDevice[], total: number) {
  const most = 1000;
  const there: AcmeDevice[] = [];
  if (lines.length > Math.ceil(total / most)) {
    for (let after: string | null = ""; after !== null; ) {
      const p: AcmeDevicePage = await read(`${base}?${new URLSearchParams({ limit: String(most), ...(after && { after }) })}`);
      there.push(...p.devices);
      after = p.next;
    }
    return there;
  }
  for (const { identifier } of lines) {
    // In order, so the one that's called exactly that comes first.
    const [d] = (await read<AcmeDevicePage>(`${base}?${new URLSearchParams({ limit: "1", prefix: identifier })}`)).devices;
    if (d?.identifier === identifier.toUpperCase()) there.push(d);
  }
  return there;
}
const until = (at: number | null | undefined) => (at ? `until ${when(at)}` : "with no last day");
/** What becomes of one that's there, said before it happens. */
function Becomes({ c }: { c: DeviceChange }) {
  const name = c.to.label ?? "";
  return (
    <li>
      <b title={c.was.identifier}>{c.was.label || c.was.identifier}</b>
      {name !== c.was.label && <span>Its name becomes {name}</span>}
      {(c.to.expires_at ?? null) !== c.was.expires_at && (
        <span>
          {upper(until(c.to.expires_at))} instead of {until(c.was.expires_at)}
        </span>
      )}
      {c.sooner && <span data-bad="">Its certificates that last longer are revoked</span>}
    </li>
  );
}
/** Which devices may get one: serial numbers, UDIDs and IMEIs, a page at a time. */
function Devices({ base, x, total, changed }: { base: string; x: Ca; total: number; changed: () => Promise<void> }) {
  const [query, setQuery] = useState("");
  const typed = useDeferredValue(query).trim();
  const [after, setAfter] = useState<string[]>([]);
  const q = new URLSearchParams({ limit: String(PAGE), ...(typed && { prefix: typed }), ...(after.length && { after: after.at(-1)! }) });
  const page = useKnown<AcmeDevicePage>(`${base}?${q}`, { read: () => read(`${base}?${q}`) });
  const again = async () => void (await Promise.all([page.again(), changed()]));
  const { busy, run } = useDo(again);
  const [adding, setAdding] = useState(false);
  const { v, set } = useFields({ text: "" });
  const found = v.text.trim() ? devicesOf(v.text) : [];
  const wrong = typeof found === "string" ? found : found.length ? undefined : "One a line";
  /** What saving would do to those that are there already, once it's been looked at. */
  const [does, setDoes] = useState<ReturnType<typeof onList>>();
  const doesWord = [does?.fresh.length && `Add ${does.fresh.length}`, does?.changed.length && `Change ${does.changed.length}`].filter(Boolean).join(", ").replace(", C", ", c") || "Done";
  const leave = () => (setAdding(false), setDoes(undefined), set("text")(""));
  const lost = (n: number) => (n ? `. ${n === 1 ? "One certificate was" : `${n} certificates were`} revoked` : "");
  const remove = async (d: AcmeDevice) => {
    if (!(await confirmAction(`Remove ${d.label || d.identifier}? It can't get a certificate any more, and the ones it got from this list are revoked.`, { action: "Remove", danger: true }))) return;
    await run(`Remove ${d.label || d.identifier}`, async () => {
      const r = await send<AcmeDevicesRemoved>("POST", `${base}/remove`, { identifiers: [d.identifier] });
      showNotice({ text: `${d.label || d.identifier} is removed${lost(r.revoked)}` });
    });
  };
  return (
    <section className="sk-trusts">
      <h3>{total ? many(total, "device") : "No devices yet"}</h3>
      {total > 6 && <Find value={query} set={(q) => (setQuery(q), setAfter([]))} label="Find a device by how its number starts" />}
      {page.error && !page.value && <Unread what="the devices" error={page.error} again={page.again} />}
      {!!page.value?.devices.length && (
        <Lines>
          {page.value.devices.map((d) => (
            <Line key={d.identifier} remove={busy ? undefined : () => void remove(d)} label={`Remove ${d.label || d.identifier}`}>
              <code data-wide title={d.identifier}>
                {d.identifier}
              </code>
              <span data-wide>{d.label}</span>
              <span className="ls-gap" />
              <span className="ls-less">{d.expires_at ? (d.expires_at <= Date.now() ? "Has ended" : `Until ${when(d.expires_at)}`) : `Added ${when(d.added_at)}`}</span>
            </Line>
          ))}
        </Lines>
      )}
      {typed && page.value && !page.value.devices.length && <p className="sk-note">No number starts like that</p>}
      {(after.length > 0 || page.value?.next) && (
        <div className="sk-actions">
          <button className="sk-button" disabled={!after.length} onClick={() => setAfter((a) => a.slice(0, -1))}>
            Before
          </button>
          <button className="sk-button" disabled={!page.value?.next} onClick={() => setAfter((a) => [...a, page.value!.next!])}>
            Next
          </button>
        </div>
      )}
      {adding ? (
        <CertForm
          back={leave}
          say={`Add devices to ${x.name}`}
          word={does ? doesWord : "Add them"}
          doing={does ? "Saving…" : "Adding them…"}
          wrong={wrong}
          save={async () => {
            if (typeof found === "string") return;
            const now = onList(found, await whichAreThere(base, found, total));
            // One that's there already is replaced, so that's looked at first, and again if it changed meanwhile.
            if ((now.changed.length || now.over.length || !now.fresh.length) && JSON.stringify(now) !== JSON.stringify(does)) return setDoes(now);
            const devices = [...now.fresh, ...now.changed.map((c) => c.to)];
            if (!devices.length) return leave();
            const r = await send<AcmeDevicesAdded>("POST", base, { devices });
            showNotice({ text: `${[r.added && `${many(r.added, "device")} added`, r.updated && `${r.updated} changed`].filter(Boolean).join(", ")}${lost(r.revoked)}` });
            leave();
            await again();
          }}
        >
          {(tried) => (
            <>
              <Input field={{ id: "text", label: "Devices", placeholder: "C02TEST0001, Front desk iPad, 2027-06-30\n00008030-0012345678901234", hint: "Serial number, UDID or IMEI, one a line. A name and a last day are optional", lines: true }} value={v.text} set={(t) => (setDoes(undefined), set("text")(t))} auto shown={tried ? wrong : undefined} />
              {does && (
                <div className="sk-there" role="status">
                  {does.changed.length > 0 && (
                    <>
                      <h4>{does.changed.length === 1 ? "One is there already, and changes" : `${does.changed.length} are there already, and change`}</h4>
                      <ul>
                        {does.changed.slice(0, 20).map((c) => (
                          <Becomes key={c.was.identifier} c={c} />
                        ))}
                      </ul>
                      {does.changed.length > 20 && <p className="sk-note">And {many(does.changed.length - 20, "more", "more")}{does.changed.slice(20).some((c) => c.sooner) && `, ${does.changed.slice(20).filter((c) => c.sooner).length} of them with an earlier last day`}.</p>}
                    </>
                  )}
                  {does.same > 0 && <p className="sk-note">{does.same === 1 ? "One is" : `${does.same} are`} there already and {does.same === 1 ? "stays" : "stay"} as {does.same === 1 ? "it is" : "they are"}.</p>}
                  {does.over.length > 0 && <p className="sk-note">{listed(does.over.slice(0, 5).map((d) => d.label || d.identifier))}{does.over.length > 5 && ` and ${does.over.length - 5} more`} {does.over.length === 1 ? "has" : "have"} ended. Write a new last day to let {does.over.length === 1 ? "it" : "them"} in again.</p>}
                </div>
              )}
            </>
          )}
        </CertForm>
      ) : (
        <AddButton onClick={() => setAdding(true)}>Add devices</AddButton>
      )}
    </section>
  );
}
