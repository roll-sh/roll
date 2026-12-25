import { useState, type FormEvent } from "react";
import { ChevronRight, SquareTerminal } from "lucide-react";
import { Switch } from "@/components/agents/ui/switch";
import { confirmAction } from "@/components/confirm-dialog";
import { esJson } from "@/lib/search-api";
import { usePageAddress } from "../address";
import { Folded } from "../settings";
import { Button } from "../states";
import { ChangeHere } from "./change-here";
import { engine, intoView, pathOf, useSearch, why } from "./data";
import { called, holds, KINDS, kindOf, noBucket, placeBody, whereIs, type Ask, type Place } from "./snapshots";
import { CopyList, countOf, heldIn, type Snaps } from "./snapshots-place";
import { forget, useTyped } from "./typed";

const enc = encodeURIComponent;

/** A bucket to keep copies in, or to read those another cluster left there. */
export function NewBucket({ kind, choose, of, made }: { kind: string; choose: (kind: string) => void; of: Snaps; made: (name: string) => void }) {
  const { cluster: c, write } = useSearch();
  if (!KINDS[kind])
    return (
      <div className="se-tools se-begins">
        <section>
          <h2>Where is the bucket?</h2>
          {Object.entries(KINDS).map(([k, { name, says }]) => (
            <button key={k} onClick={() => choose(k)}>
              <strong>{name}</strong>
              <span>{says}</span>
              <ChevronRight />
            </button>
          ))}
          <button onClick={() => write('PUT /_snapshot/my-copies\n{\n  "type": "fs",\n  "settings": {\n    "location": "my-copies"\n  }\n}')}>
            <strong>Something else</strong>
            <span>With all the engine&apos;s own settings. Opens Console</span>
            <ChevronRight />
          </button>
        </section>
      </div>
    );
  return (
    <div className="se-feed">
      <div>
        <h2>{KINDS[kind].name}</h2>
        <p>
          {c.flavor === "opensearch"
            ? "Snapshots already in it show up here."
            : "Snapshots already in it show up here. Those another Elasticsearch wrote are only read, and that's a way to move here: bring its indexes back from the bucket its snapshots are in."}
        </p>
        <Form
          kind={kind}
          others={of.places.map((p) => p.name)}
          send={async (name, body) => {
            try {
              await engine("PUT", `${pathOf(c.id)}/repositories/${enc(name)}`, body);
            } catch (e) {
              // One that can't be reached is kept by the engine all the same.
              await esJson(c.id, "DELETE", `/_snapshot/${enc(name)}`).catch(() => {});
              throw e;
            }
            await of.again();
            made(name);
          }}
        />
      </div>
    </div>
  );
}

const slug = (t: string) => t.toLowerCase().replace(/[^a-z0-9_-]+/g, "-").replace(/^[-_]+|-+$/g, "");
function Form({ kind, was, others, send, close }: { kind: string; was?: Place; others: readonly string[]; send: (name: string, body: ReturnType<typeof placeBody>) => Promise<void>; close?: () => void }) {
  const { cluster: c } = useSearch();
  const { asks } = KINDS[kind]!;
  const fresh = was ? undefined : `bucket ${kind}`;
  const open = (all: Record<string, string>) => Object.fromEntries(asks.filter((a) => !a.secret).map((a) => [a.name, all[a.name] ?? ""]));
  const [typed, type] = useTyped<Record<string, string>>(c.id, fresh, "fields", () => open(was?.settings ?? {}), open);
  const [named, name] = useTyped<string | undefined>(c.id, fresh, "name", () => undefined);
  const [reads, only] = useTyped(c.id, fresh, "reads", () => !!was?.reads);
  const [busy, work] = useState(false);
  const [wrong, say] = useState("");
  let own = named ?? was?.name ?? slug(typed.bucket || typed.container || "");
  if (named === undefined && !was) for (let n = 2, from = own; from && others.includes(own); n++) own = `${from}-${n}`;
  const submit = async (e: FormEvent) => {
    e.preventDefault();
    if (busy) return;
    const none = asks.find((a) => !a.optional && !typed[a.name]?.trim());
    if (none) return say(`${none.says} is missing.`);
    if (!/^[a-z0-9][a-z0-9_-]*$/.test(own)) return say("Give it a name of small letters, digits, dashes and underscores.");
    if (!was && others.includes(own)) return say(`There's a bucket called ${own} already.`);
    work(true);
    say("");
    try {
      await send(own, placeBody(kind, Object.fromEntries(Object.entries(typed).map(([k, v]) => [k, v.trim()])), reads, was));
      if (fresh) forget(c.id, fresh);
    } catch (e) {
      say(noBucket(why(e), typed.bucket || typed.container || ""));
      work(false);
    }
  };
  const field = (a: Ask) => {
    const more = { className: "ls-text", name: a.name, value: typed[a.name] ?? "", placeholder: a.example, spellCheck: false, autoCapitalize: "none", autoComplete: "off", onChange: (e: { target: { value: string } }) => type({ ...typed, [a.name]: e.target.value }) };
    return (
      <label key={a.name}>
        <span>
          {a.says}
          {a.optional && <small> if you need it</small>}
          {a.secret && was && <small> roll doesn&apos;t show it again, so give it once more</small>}
        </span>
        {a.long ? <textarea rows={5} {...more} className="ls-text se-code" /> : <input {...more} type={a.secret ? "password" : "text"} autoComplete={a.secret ? "new-password" : "off"} />}
        {a.hint && <small>{a.hint}</small>}
      </label>
    );
  };
  return (
    <form className="se-apps se-model" onSubmit={submit} onInput={() => say("")}>
      {asks.map(field)}
      <label className="se-switch">
        <span>
          Only read it
          <small>Nothing is written or deleted there from here. For a bucket another cluster writes to</small>
        </span>
        <Switch size="sm" checked={reads} onCheckedChange={only} />
      </label>
      {!was && (
        <Folded title="Its name here" says={own || undefined}>
          <input className="ls-text" aria-label="Its name here" value={own} spellCheck={false} autoCapitalize="none" autoComplete="off" onChange={(e) => name(e.target.value.toLowerCase())} />
        </Folded>
      )}
      {wrong && <p role="alert">{wrong}</p>}
      <div>
        <Button type="submit" data-main disabled={busy}>
          {busy ? "Looking at the bucket" : was ? "Save" : "Add it"}
        </Button>
        {close && (
          <Button disabled={busy} onClick={close}>
            Cancel
          </Button>
        )}
      </div>
    </form>
  );
}

/** One of them: whether it can be reached, what's in it, and letting go of it. */
export function OneBucket({ place: p, of, gone }: { place: Place; of: Snaps; gone: () => void }) {
  const { cluster: c, write, parentOf } = useSearch();
  const { go } = usePageAddress();
  const [busy, work] = useState("");
  const [said, tell] = useState("");
  const [wrong, say] = useState("");
  const [editing, edit] = useState<boolean>();
  const [term, find] = useState("");
  const held = of.copies[p.name];
  const unread = held && "wrong" in held ? noBucket(held.wrong, holds(p)) : "";
  const by = of.plans.filter((x) => x.into === p.name);
  const path = `/_snapshot/${enc(p.name)}`;
  const run = async (what: string, act: () => Promise<unknown>) => {
    work(what);
    say("");
    tell("");
    try {
      await act();
    } catch (e) {
      say(noBucket(why(e), holds(p)));
    }
    work("");
  };
  const remove = async () => {
    const names = by.map((x) => x.id);
    if (!(await confirmAction(`Stop using ${p.name}? The snapshots in it stay where they are, and show again once you add the bucket again.${names.length ? ` ${names.join(", ")} can't take snapshots any more then.` : ""}`, { action: "Stop using it", danger: true }))) return;
    await run("remove", async () => {
      await esJson(c.id, "DELETE", path);
      gone();
      await of.again();
    });
  };
  return (
    <div className="se-feed">
      <div>
        <header>
          <div>
            <h2>{called(p)}</h2>
            <p role="status" data-bad={unread ? true : undefined}>
              {unread ? "Can't be read" : Array.isArray(held) ? countOf(held.length) : "Reading it"}
            </p>
          </div>
          {!p.roll && (
            <div>
              <Button disabled={!!busy} onClick={() => void run("check", async () => (await esJson(c.id, "POST", `${path}/_verify`), tell(p.reads ? "It can be read." : "It can be read, written and deleted in."), await of.again()))}>
                {busy === "check" ? "Checking" : "Check it"}
              </Button>
            </div>
          )}
        </header>
        {unread && !wrong && <p role="alert">{unread}</p>}
        {wrong && (
          <p role="alert" ref={intoView}>
            {wrong}
          </p>
        )}
        {said && <p role="status">{said}</p>}
        {p.roll ? (
          <p>roll keeps these with the cluster. They share what&apos;s stored with it, and only what the cluster no longer has itself takes room. When the cluster is deleted, they go with it.</p>
        ) : editing && KINDS[p.type] ? (
          <ChangeHere close={() => edit(false)}>
            <Form
              kind={p.type}
              was={p}
              others={[]}
              close={() => edit(false)}
              send={async (name, body) => {
                // The engine keeps what it's given also when it can't reach it, and the key that worked is gone then. So it's tried under another name first.
                const trial = `${name}-try-${Date.now().toString(36)}`;
                try {
                  await engine("PUT", `${pathOf(c.id)}/repositories/${enc(trial)}`, body);
                } catch (e) {
                  throw new Error(`${noBucket(why(e), body.settings.bucket ?? body.settings.container ?? "").replace(/\.?$/, ".")} Nothing was changed.`);
                } finally {
                  await esJson(c.id, "DELETE", `/_snapshot/${enc(trial)}`).catch(() => {});
                }
                await engine("PUT", `${pathOf(c.id)}/repositories/${enc(name)}`, body);
                await of.again().catch(() => {});
                edit(false);
              }}
            />
          </ChangeHere>
        ) : (
          <dl>
            <div>
              <dt>Where</dt>
              <dd>{whereIs(p)}</dd>
            </div>
            <div>
              <dt>What it is</dt>
              <dd>{kindOf(p)}</dd>
            </div>
            {p.settings.region && (
              <div>
                <dt>Region</dt>
                <dd>{p.settings.region}</dd>
              </div>
            )}
            <div>
              <dt>Used</dt>
              <dd>{p.reads ? (parentOf(c) ? "Only read. A branch doesn't write to its parent's bucket" : "Only read") : "Read and written"}</dd>
            </div>
          </dl>
        )}
        {by.length > 0 && (
          <section>
            <h3>What takes snapshots into it</h3>
            <p>
              {by.map((x) => (
                <button key={x.id} className="ns-follow" onClick={() => go({ bucket: null, schedule: x.id })}>
                  {x.id}
                </button>
              ))}
            </p>
          </section>
        )}
        {!unread && (
          <section className="se-models se-snaps">
            <h3>Snapshots</h3>
            <CopyList copies={heldIn(of, p.name)} term={term} find={find} none={held ? "None yet." : "Reading them."} />
          </section>
        )}
        {!p.roll && (
          <footer>
            {KINDS[p.type] && !editing && <Button autoFocus={editing === false} onClick={() => edit(true)}>Change its settings</Button>}
            <Button onClick={() => write(`GET ${path}`)}>
              <SquareTerminal />
              Open in Console
            </Button>
            <Button disabled={!!busy} onClick={() => void remove()}>
              Stop using it
            </Button>
          </footer>
        )}
      </div>
    </div>
  );
}
