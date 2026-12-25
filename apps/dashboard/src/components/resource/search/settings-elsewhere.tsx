import { useEffect, useId, useRef, useState } from "react";
import { Plus, X } from "lucide-react";
import { confirmAction } from "@/components/confirm-dialog";
import { useKnown } from "@/lib/known";
import { EXPORT_STREAMS, searchApi, type ExportEncoding, type ExportStream, type SearchExport, type SearchExports } from "@/lib/search-api";
import { CopyButton } from "../copy";
import { Choice, Folded, Line, Lines, Pick, Setting } from "../settings";
import { pathOf, useSearch } from "./data";
import { CALLED, freeName, heldSays, hostOf, moved, PARTS, partsOf, sentOf, SITES, skippedSays, stateOf, targetOf, testSays, toOf, type To } from "./elsewhere";
import { AddForm, Input, Row, useWait } from "./settings-parts";

const MOST_HEADERS = 8;
const WRITTEN = [["json", "JSON"], ["protobuf", "Protobuf"]] as const;

/** Its numbers in whatever people already watch: read from an address, or sent there. */
export function Elsewhere() {
  const { cluster: c, can } = useSearch();
  const at = searchApi.prometheusUrl(c.id);
  return (
    <>
      <Setting name="Read by Prometheus, Grafana or Datadog" hint="They read its numbers from this address, with a key to roll that may look at this cluster. Reading them never wakes it.">
        <Lines>
          <Line>
            <CopyButton className="ls-copy" text={at} label={at} />
          </Line>
        </Lines>
      </Setting>
      <Sent key={c.id} may={can.manage && can.contents} />
    </>
  );
}

function Sent({ may }: { may: boolean }) {
  const { cluster: c } = useSearch();
  const [soon, look] = useState(false);
  const { value, error, again } = useKnown<SearchExports>(`${pathOf(c.id)}/export`, { every: soon ? 3000 : 30_000 });
  const all = value?.targets;
  const testing = !!all?.some((x) => x.test && "state" in x.test);
  useEffect(() => look(testing), [testing]);
  const taken = all?.map((x) => x.name) ?? [];
  return (
    <Setting name="Sent by roll" hint="Numbers every minute, and what's slow and the log as it comes. To anything that takes OpenTelemetry.">
      {(!all || !!all.length) && (
        <Lines>
          {!all && (
            <Line>
              <span>{error ? "Couldn't read where to" : "Looking…"}</span>
              {!!error && (
                <button type="button" className="ls-button" data-quiet onClick={() => void again()}>
                  Try again
                </button>
              )}
            </Line>
          )}
          {all?.map((x) => <Target key={x.name} of={x} may={may} again={again} />)}
        </Lines>
      )}
      {may && value && taken.length < value.max_targets && <Where taken={taken} saved={again} />}
      {may && value && taken.length >= value.max_targets && (
        <p className="ls-under">
          <span>{`${value.max_targets} places is the most. Take one out to add another.`}</span>
        </p>
      )}
      {!may && all && !all.length && (
        <p className="ls-under">
          <span>It isn&apos;t sent anywhere. An admin who may see what&apos;s in it can set that up.</span>
        </p>
      )}
    </Setting>
  );
}

function Target({ of: x, may, again }: { of: SearchExport; may: boolean; again: () => Promise<void> }) {
  const { cluster: c, can } = useSearch();
  const { busy, run, no } = useWait();
  const [open, show] = useState<"" | "about" | "change">("");
  const [told, tell] = useState("");
  const change = useRef<HTMLButtonElement>(null);
  const to = toOf(x.url);
  const name = to === "other" ? hostOf(x.url) : CALLED[to];
  const state = stateOf(x);
  const test = testSays(x);
  const remove = async () => {
    if (!(await confirmAction(`Stop sending to ${name}? What arrived there stays. How far it got is forgotten: set up again, it starts from then.`, { action: "Stop sending", danger: true }))) return;
    await run("remove", async () => (await searchApi.deleteExport(c.id, x.name), await again()));
  };
  const skip = async (part: ExportStream) => {
    const what = part === "audit" ? "the part of the log" : part === "slowlog" ? "the slow searches" : "the numbers";
    if (!(await confirmAction(`Leave out ${what} that ${name} won't take? They never arrive there. Whatever came after them is sent, and the log says who left them out.`, { action: "Leave them out", danger: true }))) return;
    await run(part, async () => {
      tell(skippedSays(part, (await searchApi.skipExport(c.id, x.name, part)).skipped));
      await again();
    });
  };
  return (
    <>
      <Line label={`Stop sending to ${name}`} remove={can.manage && !busy ? remove : undefined}>
        <b data-wide title={x.url}>
          {name}
        </b>
        <span data-wide className="se-sends">{partsOf(x).map((s, i) => (i ? PARTS[s].toLowerCase() : PARTS[s])).join(", ")}</span>
        <span className="ls-gap" />
        <button type="button" className="ls-button" data-quiet aria-expanded={open === "about"} onClick={() => show(open === "about" ? "" : "about")}>
          <span className={state.bad ? "se-bad" : undefined}>{state.says}</span>
        </button>
        {can.change && (
          <button type="button" className="ls-button" data-quiet disabled={!!busy || (!!x.test && "state" in x.test)} onClick={() => void run("test", async () => (await searchApi.testExport(c.id, x.name), await again()))}>
            {busy === "test" ? "Sending" : "Send a test"}
          </button>
        )}
        {may && (
          <button ref={change} type="button" className="ls-button" data-quiet aria-expanded={open === "change"} onClick={() => show(open === "change" ? "" : "change")}>
            Change
          </button>
        )}
      </Line>
      {partsOf(x).map((s) => {
        const why = heldSays(s, x.streams[s]!);
        return (
          why && (
            <Line key={s}>
              <span className="se-sent" data-bad="">
                {why}
              </span>
              {can.manage && (
                <button type="button" className="ls-button" data-quiet disabled={!!busy} onClick={() => void skip(s)}>
                  Leave it out
                </button>
              )}
            </Line>
          )
        );
      })}
      {(test || told) && (
        <Line>
          <span role="status" className="se-sent" data-bad={(!told && test?.bad) || undefined}>
            {told || test!.says}
          </span>
        </Line>
      )}
      {open === "about" && (
        <li className="se-about">
          <dl>
            {partsOf(x).flatMap((s) => [<dt key={s}>{PARTS[s]}</dt>, <dd key={`${s} sent`}>{sentOf(x.streams[s]!)}</dd>])}
            <dt>Address</dt>
            <dd>
              <code>{x.url}</code>
              {x.exact && ", used as it is"}
            </dd>
            <dt>Key</dt>
            <dd>{x.headers.length ? `In ${x.headers.join(", ")}. roll never shows it.` : "None"}</dd>
            <dt>Called</dt>
            <dd>
              <code>{x.name}</code>
              {x.encoding === "protobuf" && ", sent as Protobuf"}
            </dd>
          </dl>
        </li>
      )}
      {open === "change" && (
        <li>
          <Where
            had={x}
            taken={[]}
            saved={again}
            closed={() => {
              show("");
              change.current?.focus();
            }}
          />
        </li>
      )}
      {no && <li>{no}</li>}
    </>
  );
}

type Header = { id: number; name: string };
/** A new place, or one that's there. What's typed as its key is in its field only, and goes with the form. */
function Where({ had, taken, saved, closed }: { had?: SearchExport; taken: string[]; saved: () => Promise<void>; closed?: () => void }) {
  const { cluster: c } = useSearch();
  const [picked, pick] = useState<To>("grafana");
  const [url, type] = useState(had?.url ?? "");
  const [parts, send] = useState<ExportStream[]>(had ? partsOf(had) : [...EXPORT_STREAMS]);
  const [encoding, write] = useState<ExportEncoding>(had?.encoding ?? "json");
  const [exact, asIs] = useState(had?.exact ?? false);
  const [site, choose] = useState<string>(SITES[0][0]);
  const [renew, again] = useState(false);
  const next = useRef(1);
  const none = (): Header[] => (had?.headers.length ? had.headers : [""]).map((name) => ({ id: next.current++, name }));
  const [headers, list] = useState<Header[]>(none);
  const what = useId();
  const to = had ? toOf(url) : picked;
  const elsewhere = moved(had, url);
  const key = !had || renew || elsewhere || !had.headers.length;
  return (
    <AddForm
      label="Send them somewhere"
      verb={had ? "Save" : "Send them there"}
      busy="Saving it"
      closed={closed}
      opens={() => {
        send([...EXPORT_STREAMS]);
        write("json");
        asIs(false);
        type("");
        list(none());
      }}
      under={
        had
          ? "What you leave out stops. Switched on again, it starts from then."
          : picked === "datadog"
            ? "A test goes there at once, so you see whether it arrives. If Datadog already reads the address above, leave the numbers out, or they count twice."
            : "A test goes there at once, so you see whether it arrives."
      }
      send={async (said) => {
        const it = targetOf({ to, had, taken, parts, encoding, exact, key, site, headers: headers.map((h) => ({ name: said(`name-${h.id}`), value: said(`value-${h.id}`) })), said });
        if ("wrong" in it) return it.wrong;
        try {
          await searchApi.setExport(c.id, it.name, it.body);
        } catch (e) {
          if (/public address/.test(String((e as Error)?.message))) return "That address is inside a private network. roll only sends to public ones.";
          throw e;
        }
        await saved();
        // Whether its key works is known at once this way, and not in a few minutes.
        if (!had) await searchApi.testExport(c.id, it.name).then(saved, () => {});
      }}
    >
      {!had && (
        <Row name="To">
          <Choice label="To" value={picked} options={(["grafana", "datadog", "other"] as const).map((t) => [t, CALLED[t]] as const)} onChange={pick} />
        </Row>
      )}
      {!had && picked === "datadog" ? (
        <Row name="Site">
          <Pick label="Your Datadog site" value={site} options={SITES} onChange={choose} />
        </Row>
      ) : (
        <Row name="Address">
          <Input key={picked} name="url" label="Address" defaultValue={had?.url} placeholder={to === "grafana" ? "https://otlp-gateway-….grafana.net/otlp" : "https://otlp.example.com"} onChange={(e) => type(e.target.value)} autoFocus={!!had} />
        </Row>
      )}
      {had && to === "other" && <p>{"If its address has something after a “?”, write it again: roll doesn't show that part."}</p>}
      {!key ? (
        <Row name="Key">
          <span>{`Stays, in ${had!.headers.join(", ")}`}</span>
          <button type="button" className="ls-button" data-quiet onClick={() => again(true)}>
            Give a new one
          </button>
        </Row>
      ) : to === "grafana" ? (
        <>
          <Row name="Instance ID">
            <Input name="id" label="Instance ID" placeholder="On your stack's OpenTelemetry page" />
          </Row>
          <Row name="Token">
            <Input name="token" type="password" label="Token" placeholder="A Cloud access policy token" />
          </Row>
        </>
      ) : to === "datadog" ? (
        <Row name="API key">
          <Input name="token" type="password" label="API key" />
        </Row>
      ) : (
        headers.map((h, i) => (
          <div key={h.id} className="se-field">
            <span>{i ? "" : "Key"}</span>
            <Input name={`name-${h.id}`} label="Header" placeholder="Authorization" defaultValue={h.name} />
            <Input name={`value-${h.id}`} type="password" label="Its value" placeholder={i ? "" : "Bearer …"} />
            {headers.length > 1 ? (
              <button type="button" className="ls-button" data-quiet aria-label="Take this header out" onClick={() => list(headers.filter((o) => o !== h))}>
                <X />
              </button>
            ) : (
              <button type="button" className="ls-button" data-quiet aria-label="Another header" onClick={() => list([...headers, { id: next.current++, name: "" }])}>
                <Plus />
              </button>
            )}
          </div>
        ))
      )}
      {key && to === "other" && headers.length > 1 && headers.length < MOST_HEADERS && (
        <Row name="">
          <button type="button" className="ls-button" data-quiet onClick={() => list([...headers, { id: next.current++, name: "" }])}>
            <Plus />
            Another header
          </button>
        </Row>
      )}
      {elsewhere && <p>It&apos;s another place, so it needs its key again.</p>}
      <div className="se-field" role="group" aria-labelledby={what}>
        <span id={what}>What</span>
        {EXPORT_STREAMS.map((s) => (
          <label key={s} className="se-tick">
            <input type="checkbox" checked={parts.includes(s)} onChange={(e) => send(EXPORT_STREAMS.filter((o) => (o === s ? e.target.checked : parts.includes(o))))} />
            {PARTS[s]}
          </label>
        ))}
      </div>
      {parts.includes("slowlog") && <p>Slow searches go with what was searched for.</p>}
      {(had || picked === "other") && (
        <Folded title="More" says={exact || encoding === "protobuf" ? [encoding === "protobuf" && "Protobuf", exact && "address as it is"].filter(Boolean).join(", ") : undefined}>
          <Row name="Written as">
            <Choice label="Written as" value={encoding} options={WRITTEN} onChange={write} />
          </Row>
          <label className="se-tick">
            <input type="checkbox" checked={exact} onChange={(e) => asIs(e.target.checked)} />
            Use the address as it is, without adding /v1/metrics and /v1/logs
          </label>
          {!had && (
            <Row name="Called">
              <Input name="name" label="What it's called" placeholder={freeName(picked, taken)} maxLength={32} />
            </Row>
          )}
        </Folded>
      )}
    </AddForm>
  );
}
