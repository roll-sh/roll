import { useId, useState } from "react";
import { Switch } from "@/components/agents/ui/switch";
import { confirmAction } from "@/components/confirm-dialog";
import { noticeFailed, showNotice } from "@/lib/notice";
import { toDo } from "@/lib/reauth";
import { type Op, type Required, type Secret as Written } from "@/lib/secrets-api";
import { DEFAULT_HEADER, hostsBody, hostsForm, type HostsForm } from "@/lib/secrets-hosts";
import { usePageAddress } from "../address";
import { Pick, TextField } from "../settings";
import { Fact, Fold } from "../values";
import { folderOf, idOf, useApi, useRequired, values, folderPath, folderWrong } from "./data";
import type { Room } from "./one";
import { givesAway, listed } from "./words";
import { useWrite } from "./write";

const types = [
  ["", "Anything"],
  ["url", "An address (URL)"],
  ["int", "A whole number"],
  ["port", "A port"],
  ["bool", "true or false"],
  ["json", "JSON"],
  ["email", "An email address"],
  ["totp", "A one-time code's key"],
] as const;
const sights = [
  ["secret", "A secret"],
  ["plain", "Not a secret"],
  ["sensitive", "Never shown"],
] as const;
/** Tags that mean something to roll. They have a control of their own, and typing the others leaves them alone. */
export const ours = (tag: string) => tag === "sensitive" || tag === "plain" || tag === "no-inherit" || tag.startsWith("use-");
const day = (ms: number | null) => (ms ? new Date(ms).toISOString().slice(0, 10) : "");

/** Everything about it but its value. What's the same in every environment is changed in all of them at once. */
export function Details({ room, about }: { room: Room; about: Readonly<Record<string, Written>> }) {
  const { of, project, can, s, rule } = room;
  const api = useApi(project.id);
  const { go } = usePageAddress();
  const { write, busy, nameOf } = useWrite(project.id, of);
  const required = useRequired(project.id);
  const [hosts, setHosts] = useState(false);
  const own = Object.entries(about).filter(([env, d]) => d.source.kind === "own" && !s.cells[env]?.personal);
  /** Where they may change it: what's set everywhere at once is set in these. */
  const mine = own.filter(([env]) => of.may(env));
  const envs = mine.map(([env]) => env);
  const may = mine.length > 0;
  if (!own.length && !rule) return null;

  /** What they all have, or nothing where they differ. */
  const all = <T,>(get: (d: Written) => T): T | undefined => {
    const first = own[0] && get(own[0][1]);
    return own.every(([, d]) => JSON.stringify(get(d)) === JSON.stringify(first)) ? first : undefined;
  };
  const change = (what: string, op: (d: Written) => Partial<Omit<Op & { op: "set" }, "op" | "key">>, on = envs) =>
    write(
      mine.filter(([env]) => on.includes(env)).map(([env, d]) => ({ env, path: s.path, ops: [{ op: "set", key: s.key, if_version: d.version, ...op(d) }] })),
      { done: `Saved ${s.key}'s ${what}`, failed: `Couldn't save ${s.key}'s ${what}`, message: `${what} of ${s.key}` },
    );
  const note = all((d) => d.comment);
  const tags = all((d) => d.tags.filter((t) => !ours(t)));
  const sight = all((d) => (d.tags.includes("sensitive") ? "sensitive" : d.tags.includes("plain") ? "plain" : "secret"));
  const stays = own.some(([, d]) => d.tags.includes("no-inherit"));
  const linked = own.some(([, d]) => d.link);
  const bound = own.find(([, d]) => d.hosts)?.[1].hosts;
  const differs = "Not the same everywhere";

  const see = async (to: string) => {
    if (to === "sensitive" && !(await confirmAction(`Never show ${s.key} again? Only services on roll get its value, nobody can look at it or copy it, and syncs leave it out. It stays that way until it's deleted.`, { action: "Never show it", danger: false }))) return;
    void change("tags", (d) => ({ tags: [...d.tags.filter((t) => t !== "plain" && t !== "sensitive"), ...(to === "secret" ? [] : [to])] }));
  };
  const keep = async () => {
    if (await confirmAction(`Keep ${s.key} out of previews? An environment made from this one doesn't get it. It stays that way until it's deleted.`, { action: "Keep it out", danger: false })) void change("tags", (d) => ({ tags: [...new Set([...d.tags, "no-inherit"])] }));
  };
  const move = async (to: string) => {
    const path = folderPath(to);
    if (path === s.path) return;
    const how = await write(
      own.map(([env, d]) => ({ env, path: s.path, ops: [{ op: "move", key: s.key, to: path, if_version: d.version }] })),
      { done: `Moved ${s.key} to ${path === "/" ? "the top" : path.slice(1)}`, failed: `Couldn't move ${s.key}`, message: `moved ${s.key} to ${path}`, undone: () => go({ item: s.id }, true) },
    );
    if (how === "done") go({ item: idOf(path, s.key) }, true);
  };
  /** They get the value itself again. No Undo: what was read by then stays read. */
  const loose = async () => {
    if (!(await confirmAction(givesAway(s.key), { action: "Let them have it", danger: false }))) return;
    try {
      for (const [env, d] of own) if (d.hosts) await toDo(`Let sandboxes have ${s.key} in ${nameOf(env)}`, () => api.clearHosts(env, s.key, s.path));
      showNotice({ text: `Sandboxes and previews get ${s.key} itself now` });
    } catch (e) {
      noticeFailed("Couldn't save that", e);
    }
    of.changed();
  };
  /** The project's list is saved whole, so it's read again right before. */
  const demand = async (next: Partial<Required> | null, say: string) => {
    const put = async (row: Partial<Required> | null) => {
      const list = await api.required();
      const old = list.find((r) => r.key === s.key && r.path === s.path);
      await api.setRequired([...list.filter((r) => r !== old), ...(row ? [{ comment: "", ...old, ...row, key: s.key, path: s.path }] : [])]);
      void required.again();
      of.changed();
      return old;
    };
    try {
      const old = await put(next);
      const back = next && old ? { type: undefined, pattern: undefined, owner: undefined, ...old } : (old ?? null);
      showNotice({ text: say, action: { label: "Undo", run: () => void put(back).then(() => showNotice({ text: "Undone" }), (e) => noticeFailed("Couldn't undo it", e)) } });
    } catch (e) {
      noticeFailed("Couldn't save that", e);
    }
  };

  const says = [rule?.owner, ...(tags ?? []), sight === "plain" && "not a secret", sight === "sensitive" && "never shown", bound && "only to " + listed(bound.hosts)].filter(Boolean).join(", ");
  return (
    <Fold title="Details" says={says}>
      <div className="sk-facts" aria-busy={busy || undefined}>
        {own.length > 0 && (
          <>
            <Fact name="Note">{may ? <TextField words name="Note" value={note ?? ""} placeholder={note === undefined ? differs : "None"} save={(comment) => void change("note", () => ({ comment }))} /> : <b>{note || "None"}</b>}</Fact>
            <Fact name="Tags">
              {may ? (
                <TextField
                  name="Tags"
                  value={tags?.join(", ") ?? ""}
                  placeholder={tags ? "None" : differs}
                  wrong={(v) => (v.split(/[\s,]+/).filter(Boolean).every((t) => /^[a-z0-9-]{1,32}$/.test(t)) ? (v.split(/[\s,]+/).some(ours) ? "That one has its own setting below" : undefined) : "Small letters, digits and -")}
                  save={(v) => void change("tags", (d) => ({ tags: [...new Set([...d.tags.filter(ours), ...v.split(/[\s,]+/).filter(Boolean)])] }))}
                />
              ) : (
                <b>{tags?.join(", ") || "None"}</b>
              )}
            </Fact>
            <Fact name="Folder">
              {can.manage ? <TextField name="Folder" value={folderOf(s)} placeholder="None" wrong={folderWrong} save={(v) => void move(v)} /> : <b>{folderOf(s) || "None"}</b>}
            </Fact>
            {!linked && may && (
              <>
                {values(s, of)
                  .filter((r) => r.cell && r.envs.some((e) => envs.includes(e.slug)))
                  .map((r, _, runs) => {
                    const at = about[r.envs[0].slug]?.expires_at ?? null;
                    const where = r.envs.map((e) => e.slug).filter((e) => envs.includes(e));
                    return (
                      <Fact key={where[0]} name={runs.length > 1 ? `Ends in ${listed(where.map(nameOf))}` : "Ends"}>
                        <EndsOn key={day(at)} at={at} label={`When it ends in ${listed(where.map(nameOf))}`} save={(expires_at) => void change("end", () => ({ expires_at }), where)} />
                      </Fact>
                    );
                  })}
                <Fact name="Treat it as">{sight === "sensitive" ? <b>Never shown</b> : <Pick label="Whether it's a secret" value={sight ?? differs} options={sights} onChange={(v) => void see(v)} />}</Fact>
              </>
            )}
            {may && (
              <Fact name="Previews get it too">
                <Switch size="sm" checked={!stays} disabled={stays || busy} onCheckedChange={() => void keep()} aria-label="Previews get it too" title={stays ? "It stays out of previews until it's deleted" : undefined} />
              </Fact>
            )}
          </>
        )}
        {can.manage && (
          <>
            <Fact name="Every environment needs it">
              <Switch size="sm" checked={!!rule} onCheckedChange={(on) => void demand(on ? {} : null, on ? `Every environment needs ${s.key} now` : `${s.key} may be missing now`)} aria-label="Every environment needs it" />
            </Fact>
            {rule && (
              <>
                <Fact name="Who supplies it">
                  <TextField words name="Who supplies it" value={rule.owner ?? ""} placeholder="Nobody named" save={(owner) => void demand({ owner: owner || undefined }, "Saved who supplies it")} />
                </Fact>
                <Fact name="Its value is">
                  <Pick label="What its value has to be" value={rule.type ?? ""} options={types} onChange={(type) => void demand({ type: type || undefined }, "Saved what it has to be")} />
                </Fact>
                <Fact name="And matches">
                  <TextField
                    name="A pattern its value matches"
                    value={rule.pattern ?? ""}
                    placeholder="Anything"
                    wrong={(v) => {
                      try {
                        return void new RegExp(v);
                      } catch {
                        return "That isn't a regular expression";
                      }
                    }}
                    save={(pattern) => void demand({ pattern: pattern || undefined }, "Saved what it has to match")}
                  />
                </Fact>
              </>
            )}
            {own.length > 0 && own.every(([, d]) => d.link?.mode !== "dynamic") && (
              <>
                <Fact name="A stand-in for sandboxes and previews">
                  <Switch size="sm" checked={!!bound || hosts} disabled={busy} onCheckedChange={(on) => (on ? setHosts(true) : bound ? void loose() : setHosts(false))} aria-label="A stand-in for sandboxes and previews" />
                </Fact>
                {bound && !hosts && (
                  <Fact name="They send it only to">
                    <button className="sk-button" onClick={() => setHosts(true)}>
                      {listed(bound.hosts)}
                    </button>
                  </Fact>
                )}
              </>
            )}
          </>
        )}
      </div>
      {hosts && <Bound room={room} envs={envs} now={hostsForm(bound)} close={() => setHosts(false)} />}
    </Fold>
  );
}

/** Saved when it's left, as a date typed by hand is a date three times before it's done. */
function EndsOn({ at, label, save }: { at: number | null; label: string; save: (at: number | null) => void }) {
  const [open, setOpen] = useState(at !== null);
  if (!open)
    return (
      <button className="sk-button sk-never" aria-label={`${label}: never`} onClick={() => setOpen(true)}>
        Never
      </button>
    );
  return (
    <input
      autoFocus={at === null}
      type="date"
      className="sk-date"
      defaultValue={day(at)}
      aria-label={label}
      onBlur={(e) => {
        const to = e.currentTarget.value;
        if (!to && at === null) setOpen(false);
        if (to !== day(at) && !e.currentTarget.validity.badInput) save(to ? Date.parse(to + "T00:00:00Z") : null);
      }}
      onKeyDown={(e) => {
        if (e.key === "Enter") e.currentTarget.blur();
        if (e.key !== "Escape") return;
        e.preventDefault();
        e.stopPropagation();
        e.currentTarget.value = day(at);
        e.currentTarget.blur();
      }}
    />
  );
}

/** A sandbox holds a stand-in for it, and roll puts the value in on the way to these hosts (docs/secrets.md, "Using a key without seeing it"). */
function Bound({ room, envs, now, close }: { room: Room; envs: readonly string[]; now: HostsForm; close: () => void }) {
  const { of, project, s } = room;
  const api = useApi(project.id);
  const [form, set] = useState(now);
  const [busy, setBusy] = useState(false);
  const why = useId();
  const body = hostsBody(form);
  const p = form.placement;
  const wrong = form.hosts.trim() && typeof body === "string" ? body : undefined;
  const run = async (each: (env: string) => Promise<unknown>, say: string) => {
    setBusy(true);
    try {
      for (const env of envs) await each(env);
      showNotice({ text: say });
      close();
    } catch (e) {
      noticeFailed("Couldn't save that", e);
    }
    setBusy(false);
    of.changed();
  };
  return (
    <form
      className="sk-box"
      onSubmit={(e) => {
        e.preventDefault();
        if (typeof body !== "string") void run((env) => api.setHosts(env, s.key, body, s.path), `Sandboxes send ${s.key} only to ${listed(body.hosts)} now`);
      }}
      onKeyDown={(e) => {
        if (e.key !== "Escape") return;
        e.preventDefault();
        e.stopPropagation();
        close();
      }}
    >
      <p>They hold a stand-in. roll puts the value in on the way to these hosts.</p>
      <span className="sk-typed">
        <textarea autoFocus rows={1} aria-label="Hosts" value={form.hosts} placeholder="api.stripe.com" spellCheck={false} autoCapitalize="off" onChange={(e) => set({ ...form, hosts: e.target.value })} />
      </span>
      <div className="sk-where">
        <Pick label="Where it goes" value={p.kind} options={[["header", "In the header"], ["query", "In the address, as"]] as const} onChange={(kind) => set({ ...form, placement: kind === "header" ? { kind, header: DEFAULT_HEADER } : { kind, query: "api_key" } })} />
        <span className="sk-typed">
          <input
            aria-label={p.kind === "header" ? "Header, with {} for the value" : "Parameter"}
            aria-invalid={!!wrong || undefined}
            aria-describedby={wrong ? why : undefined}
            value={p.kind === "header" ? p.header : p.query}
            spellCheck={false}
            autoCapitalize="off"
            onChange={(e) => set({ ...form, placement: p.kind === "header" ? { kind: "header", header: e.target.value } : { kind: "query", query: e.target.value } })}
          />
        </span>
      </div>
      {wrong && (
        <span className="sk-bad" id={why} role="status">
          {wrong}
        </span>
      )}
      <Fact name="Also code nobody approved, as a fork's preview">
        <Switch size="sm" checked={form.untrusted} onCheckedChange={(untrusted) => set({ ...form, untrusted })} aria-label="Also code nobody approved" />
      </Fact>
      <div className="sk-actions">
        <button type="button" className="sk-button" onClick={close}>
          Cancel
        </button>
        <button className="sk-button sk-primary" disabled={busy || typeof body === "string"}>
          {busy ? "Saving…" : "Save"}
        </button>
      </div>
    </form>
  );
}
