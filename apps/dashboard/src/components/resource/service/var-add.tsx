import { useEffect, useLayoutEffect, useMemo, useRef, useState, type DragEvent, type FormEvent, type ReactNode } from "react";
import { Dices, FileUp, Lock, LockOpen } from "lucide-react";
import { confirmAction } from "@/components/confirm-dialog";
import { appsApi, toEnv, VARIABLE_NAME, type EnvironmentDiff } from "@/lib/apps-api";
import { looksSecret } from "@/lib/secret-names";
import { generateValue } from "@/lib/secrets-generate";
import { open, read } from "../pasted";
import { Failed, Wait } from "../states";
import { Chips, Panel } from "../values";
import { listed } from "./model";
import { SealIt, ValueField } from "./var-value";
import { takes } from "./variable";
import { asName, folderOf, isOwn, useWrite, type Column, type Part, type Vars } from "./vars";

const many = (n: number, one: string) => `${n} ${n === 1 ? one : one + "s"}`;
/** A new one as it's typed, or a pasted .env. In this page's memory and nowhere else. */
export type New = { name: string; value: string; text: string; into?: string[]; /** Ticked or unticked against what it starts as. */ turned: string[]; /** Sealed or not because somebody said so, whatever its name is. */ seal?: boolean; seals?: Readonly<Record<string, boolean>> };
export const NONE: New = { name: "", value: "", text: "", turned: [] };

function Form({ title, close, over, children, ...rest }: { title: ReactNode; close: () => void; over?: boolean; children: ReactNode; onSubmit: () => void; onDragOver?: (e: DragEvent) => void; onDragLeave?: () => void; onDrop?: (e: DragEvent) => void; form?: React.RefObject<HTMLFormElement | null> }) {
  const { onSubmit, form, ...drag } = rest;
  return (
    <Panel title={title} close={close}>
      <form
        {...drag}
        ref={form}
        className="sk-scroll sk-add"
        data-over={over || undefined}
        onKeyDown={(e) => {
          if (e.key !== "Escape" || e.defaultPrevented) return;
          e.preventDefault();
          close();
        }}
        onSubmit={(e: FormEvent) => {
          e.preventDefault();
          onSubmit();
        }}
      >
        {children}
      </form>
    </Panel>
  );
}

/** One typed in, or a whole .env pasted into either field. */
export function Add({ of, now, set, close }: { of: Vars; now: New; set: (n: New) => void; close: () => void }) {
  const { id, service, vars, desk } = of;
  const { write, busy } = useWrite(of);
  const [over, setOver] = useState(false);
  const form = useRef<HTMLFormElement>(null);
  const first = useRef<HTMLInputElement>(null);
  const picker = useRef<HTMLInputElement>(null);
  const saves = useRef<HTMLButtonElement>(null);
  const folder = folderOf(id);
  const may = of.columns.filter((c) => c.rights.deploy);
  const put = (n: Partial<New>) => set({ ...now, ...n });
  const { value, text, turned } = now;
  const into = now.into ?? [may.find((c) => c.slug === desk.app.name)?.slug ?? may[0]?.slug].filter(Boolean);
  const at = may.filter((c) => into.includes(c.slug));
  const where = listed(at.map((c) => c.name));
  const own = useMemo(() => vars.filter((v) => v.from === "own").map((v) => v.name), [vars]);
  const has = (name: string) => at.filter((c) => isOwn(vars.find((v) => v.name === name)?.cells[c.slug], folder));

  const { given, wrong } = useMemo(() => read(text), [text]);
  const rows = given.map((g) => {
    const there = has(g.key);
    // What's there already stays, unless somebody ticks it.
    const on = there.length > 0 === turned.includes(g.key);
    // Where it's set already it stays as it is, sealed or not.
    const fresh = on && there.length < at.length;
    return { ...g, there, on, fresh, sealed: fresh && (now.seals?.[g.key] ?? looksSecret(g.key)) };
  });
  const going = rows.filter((r) => r.on);
  const sealing = rows.filter((r) => r.sealed);
  const secret = rows.filter((r) => r.fresh && looksSecret(r.key));

  const name = asName(now.name);
  const already = has(name);
  const badName = now.name.trim() && !VARIABLE_NAME.test(name) ? "Letters, digits and _" : null;
  const fresh = at.filter((c) => !already.includes(c));
  const isNew = !at.length || fresh.length > 0;
  const seal = isNew && (now.seal ?? looksSecret(name));
  const ready = !busy && at.length > 0 && (text ? going.length > 0 : !!name && !!value && !badName);

  // The field it was pasted into is gone, and Enter saves what's listed.
  const pasted = !!text;
  useLayoutEffect(() => {
    if (pasted) saves.current?.focus({ preventScroll: true });
  }, [pasted]);

  const paste = (raw: string) => {
    const { given } = read(raw);
    // One value with an = in it is still one value.
    if (!given.length || (given.length === 1 && (now.name || !/^\s*(export\s+)?[A-Za-z_]\w*\s*=/.test(raw)))) return false;
    put({ text: raw, turned: [], seals: undefined });
    return true;
  };
  const drop = (e: DragEvent) => {
    e.preventDefault();
    setOver(false);
    if (e.dataTransfer.files.length) void open(e.dataTransfer.files[0], (t) => put({ text: t }));
    else paste(e.dataTransfer.getData("text"));
  };
  const save = async () => {
    if (!ready) return;
    const values = text ? going.map((g) => [g.key, g.value] as const) : [[name, value] as const];
    const replaced = values.some(([k]) => has(k).length);
    const sealed = text ? sealing.map((r) => r.key) : seal ? [name] : [];
    const sealedIn = (c: Column) => sealed.filter((k) => !has(k).includes(c));
    const ok = await write(
      at.map((c): Part => ({ env: c.slug, change: { set: Object.fromEntries(values), ...(sealedIn(c).length && { seal: sealedIn(c) }) }, ...(!replaced && { back: { unset: values.map(([k]) => k) } }) })),
      { done: `Saved ${text ? many(going.length, "variable") : name} in ${where}${text && sealed.length ? `, ${sealed.length} sealed` : ""}. ${takes(of, into, [], going.length > 1)}`, failed: `Couldn't save ${text ? "them" : name}` },
    );
    if (!ok) return;
    if (text) return (set({ ...NONE, into: now.into }), close());
    // Ready for the next one.
    set({ ...NONE, into: now.into });
    first.current?.focus({ preventScroll: true });
  };

  return (
    <Form
      title={text ? `${many(given.length, "variable")} pasted` : "Add a variable"}
      close={close}
      over={over}
      form={form}
      onSubmit={() => void save()}
      onDragOver={(e) => {
        e.preventDefault();
        setOver(true);
      }}
      onDragLeave={() => setOver(false)}
      onDrop={drop}
    >
      {!text && (
        <>
          <div className="sk-field">
            <span id="ap-name">Name</span>
            <span className="sk-typed">
              <input
                ref={first}
                autoFocus
                aria-labelledby="ap-name"
                aria-invalid={!!badName || undefined}
                aria-describedby="ap-name-says"
                value={now.name}
                placeholder={desk.asked.add === "paste" ? "Paste your .env here" : "NAME, or paste a .env"}
                spellCheck={false}
                autoComplete="off"
                autoCapitalize="off"
                onChange={(e) => put({ name: e.target.value })}
                onPaste={(e) => {
                  if (paste(e.clipboardData.getData("text"))) e.preventDefault();
                }}
              />
            </span>
            <span id="ap-name-says" role="status" className={badName ? "sk-bad" : "ap-says"}>
              {badName ?? (
                <>
                  {name !== now.name.trim() && <>Saved as <code>{name}</code>. </>}
                  {already.length > 0 && `It's set in ${listed(already.map((c) => c.name))} already, this replaces it`}
                </>
              )}
            </span>
          </div>
          <div className="sk-field">
            <span>
              Value
              <button type="button" className="sk-button" onClick={() => put({ value: generateValue(48) })}>
                <Dices />
                Random
              </button>
            </span>
            <ValueField desk={desk} own={own} value={value} set={(value) => put({ value })} label="Value" paste={paste} enter={() => void save()} />
            {isNew && (
              <SealIt on={seal} set={(seal) => put({ seal })} service={service}>
                it for good{already.length > 0 && ` in ${listed(fresh.map((c) => c.name))}`}
              </SealIt>
            )}
          </div>
        </>
      )}
      {may.length > 1 && (
        <div className="sk-field">
          <span>In</span>
          <Chips label="Environments" of={may} on={into} set={(into) => put({ into })} />
        </div>
      )}
      {text && (
        <ul className="sk-pasted">
          {rows.map((r) => (
            <li key={r.key} data-off={!r.on || undefined}>
              <label>
                <input type="checkbox" checked={r.on} onChange={() => put({ turned: turned.includes(r.key) ? turned.filter((k) => k !== r.key) : [...turned, r.key] })} />
                <code title={r.key}>{r.key}</code>
              </label>
              <span data-replaces={(r.on && r.there.length > 0) || undefined}>{!r.there.length ? "New" : r.on ? "Replaces it" : r.there.length < at.length ? `Already in ${listed(r.there.map((c) => c.name))}` : "Already there"}</span>
              {r.fresh && (
                <button type="button" className="sk-button sk-icon ap-seals" aria-pressed={r.sealed} aria-label={`Seal ${r.key}`} title={r.sealed ? "It's sealed when you save. Press to keep it readable" : "Seal it for good"} onClick={() => put({ seals: { ...now.seals, [r.key]: !r.sealed } })}>
                  {r.sealed ? <Lock /> : <LockOpen />}
                </button>
              )}
            </li>
          ))}
          {wrong.map((w) => (
            <li key={w} className="sk-bad">
              {w}. It's left out
            </li>
          ))}
        </ul>
      )}
      {(sealing.length > 0 || secret.length > 0) && (
        <SealIt on={sealing.length > 0} set={(on) => put({ seals: on ? undefined : { ...now.seals, ...Object.fromEntries(sealing.map((r) => [r.key, false])) } })} service={service} many={(sealing.length || secret.length) > 1}>
          {sealing.length > 1 ? `${sealing.length} of them` : sealing.length ? sealing[0].key : secret.length > 1 ? `the ${secret.length} that look secret` : secret[0].key} for good{(sealing.length ? sealing : secret).some((r) => r.there.length) && " where it's new"}
        </SealIt>
      )}
      {at.length > 0 && <p className="sk-takes">{takes(of, into, [], going.length > 1)}.</p>}
      <div className="sk-actions">
        {text ? (
          <button type="button" className="sk-button sk-start" onClick={() => put({ text: "", turned: [], seals: undefined })}>
            Start over
          </button>
        ) : (
          <button type="button" className="sk-button sk-start" onClick={() => picker.current?.click()}>
            <FileUp />
            Open a .env
          </button>
        )}
        <input
          ref={picker}
          type="file"
          hidden
          aria-label="Open a .env"
          onChange={(e) => {
            void open(e.target.files?.[0], (t) => put({ text: t }));
            e.target.value = "";
          }}
        />
        <button type="submit" ref={saves} className="sk-button sk-primary" disabled={!ready}>
          {busy ? "Saving…" : text ? `Save ${going.length || ""}` : already.length ? "Replace it" : "Save"}
        </button>
      </div>
    </Form>
  );
}

/** Another environment's values, used here too. The server copies them: none of them is opened. */
export function Bring({ of, from, to, close }: { of: Vars; from: Column; to: Column; close: () => void }) {
  const { write, busy } = useWrite(of);
  const [diff, setDiff] = useState<{ value?: EnvironmentDiff["variables"]; error?: Error }>({});
  const [turned, turn] = useState<readonly string[]>([]);
  const [n, again] = useState(0);
  useEffect(() => {
    let gone = false;
    appsApi.diff(of.id, to.slug, from.slug).then((d) => !gone && setDiff({ value: d.variables }), (error: Error) => !gone && setDiff({ error }));
    return () => void (gone = true);
  }, [of.id, from.slug, to.slug, n]);
  const v = diff.value;
  const rows = v ? [...v.missing.map((m) => ({ name: m.name, sealed: m.sealed, on: !m.sealed && !turned.includes(m.name), says: m.sealed ? "Sealed, can't be copied" : "New" })), ...(v.differ ?? []).map((name) => ({ name, sealed: false, on: turned.includes(name), says: turned.includes(name) ? "Replaces it" : "Has another value" }))] : [];
  const going = rows.filter((r) => r.on);
  const save = async () => {
    if (!going.length || busy) return;
    const names = going.map((r) => r.name);
    const replaced = names.some((x) => v!.differ?.includes(x));
    const ok = await write([{ env: to.slug, change: { copy_from: from.slug, copy: names }, ...(!replaced && { back: { unset: names } }) }], { done: `${to.name} has ${many(names.length, "variable")} from ${from.name}. ${takes(of, [to.slug], [], names.length > 1)}`, failed: "Couldn't bring them over" });
    if (ok) close();
  };
  return (
    <Form title={`From ${from.name} to ${to.name}`} close={close} onSubmit={() => void save()}>
      {diff.error ? (
        <Failed what="what differs" error={diff.error} again={async () => again(n + 1)} />
      ) : !v ? (
        <Wait />
      ) : rows.length ? (
        <ul className="sk-pasted">
          {rows.map((r) => (
            <li key={r.name} data-off={!r.on || undefined}>
              <label>
                <input type="checkbox" checked={r.on} disabled={r.sealed} onChange={() => turn(turned.includes(r.name) ? turned.filter((k) => k !== r.name) : [...turned, r.name])} />
                <code title={r.name}>{r.name}</code>
              </label>
              <span data-replaces={(r.on && r.says === "Replaces it") || undefined}>{r.says}</span>
            </li>
          ))}
        </ul>
      ) : (
        <p className="sk-note">
          {to.name} has all that {from.name} has{v.differ ? ", with the same values" : ""}.
        </p>
      )}
      {rows.length > 0 && (
        <>
          <p className="sk-takes">{takes(of, [to.slug], [], going.length > 1)}.</p>
          <div className="sk-actions">
            <button type="submit" className="sk-button sk-primary" disabled={!going.length || busy}>
              {busy ? "Copying…" : `Copy ${going.length || ""}`}
            </button>
          </div>
        </>
      )}
    </Form>
  );
}

const COVERED = "••••••••";
/** All of one environment's as text. What's stored stays covered in it: a line left as it is keeps its value. */
export function AsText({ of, at, text: typed, setText, close }: { of: Vars; at: Column; text: string | undefined; setText: (text: string | undefined) => void; close: () => void }) {
  const { id, vars, service } = of;
  const { write, busy } = useWrite(of);
  const folder = folderOf(id);
  const own = vars.flatMap((v) => (isOwn(v.cells[at.slug], folder) ? [{ name: v.name, cell: v.cells[at.slug]! }] : []));
  // eslint-disable-next-line react-hooks/exhaustive-deps -- as it was when it opened: what somebody else changes meanwhile isn't typed over
  const was = useMemo(() => Object.fromEntries(own.map(({ name, cell }) => [name, cell.reference ?? (cell.masked ? COVERED : "")])), [at.slug]);
  const start = Object.entries(was).map(([k, v]) => (v === COVERED ? `${k}=${COVERED}\n` : toEnv({ [k]: v }))).join("");
  const text = typed ?? start;
  const { given, wrong } = useMemo(() => read(text), [text]);
  const set = Object.fromEntries(given.filter((g) => g.value !== COVERED && was[g.key] !== g.value).map((g) => [g.key, g.value]));
  const lost = given.filter((g) => g.value === COVERED && was[g.key] !== COVERED).map((g) => g.key);
  const unset = Object.keys(was).filter((k) => !given.some((g) => g.key === k));
  const fresh = Object.keys(set).filter((k) => !(k in was)).length;
  const changes = Object.keys(set).length + unset.length;
  const says = [fresh && `${fresh} new`, Object.keys(set).length - fresh && `${Object.keys(set).length - fresh} changed`, unset.length && `${unset.length} deleted`].filter(Boolean).join(", ");
  const save = async () => {
    if (!changes || busy || wrong.length || lost.length) return;
    if (unset.length && !(await confirmAction(`Delete ${unset.length > 5 ? many(unset.length, "variable") : listed(unset)} in ${at.name}? ${service} runs without ${unset.length > 1 ? "them" : "it"} from its next deploy, and what ${unset.length > 1 ? "they" : "it"} held is gone.`, { action: "Save", danger: true }))) return;
    const ok = await write([{ env: at.slug, change: { set, unset } }], { done: `Saved ${at.name}'s variables: ${says}. ${takes(of, [at.slug], [], true)}`, failed: "Couldn't save them" });
    if (ok) (setText(undefined), close());
  };
  return (
    <Form title={`${at.name} as a .env`} close={close} onSubmit={() => void save()}>
      <textarea className="ap-env-text" autoFocus aria-label={`${at.name}'s variables as a .env`} spellCheck={false} autoComplete="off" autoCapitalize="off" value={text} onChange={(e) => setText(e.target.value)} />
      <p className="sk-takes" role="status" data-bad={wrong.length + lost.length > 0 || undefined}>
        {wrong.length > 0 ? wrong.join(". ") : lost.length > 0 ? `${listed(lost)} has no value here to keep` : changes ? says : `Leave ${COVERED} to keep a value. A line taken out is deleted.`}
      </p>
      <div className="sk-actions">
        {typed !== undefined && (
          <button type="button" className="sk-button sk-start" onClick={() => setText(undefined)}>
            Start over
          </button>
        )}
        <button type="submit" className="sk-button sk-primary" disabled={!changes || busy || wrong.length + lost.length > 0}>
          {busy ? "Saving…" : "Save"}
        </button>
      </div>
    </Form>
  );
}
