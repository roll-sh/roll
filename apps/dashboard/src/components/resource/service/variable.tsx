import { useLayoutEffect, useMemo, useRef, useState } from "react";
import { ArrowUpRight, Check, Copy, Ellipsis, Eye, EyeOff, KeyRound, Lock, Pencil, Plus, Trash2 } from "lucide-react";
import { Menu, MenuItem, MenuPopup, MenuSeparator, MenuTrigger } from "@/components/agents/ui/menu";
import { Switch } from "@/components/agents/ui/switch";
import { confirmAction } from "@/components/confirm-dialog";
import { noticeFailed } from "@/lib/notice";
import { toDo } from "@/lib/reauth";
import { looksSecret } from "@/lib/secret-names";
import { needsApproval, secretsApi } from "@/lib/secrets-api";
import { useCopied } from "../top-row";
import { AskAdmins } from "../people";
import { Pick, TextField } from "../settings";
import { Chips, CopyValue, Fact, Origin, Panel, ShownValue, useShown, type OneShown } from "../values";
import { isLost, Mend, useLinkNamed, useLinks, whyLost } from "./links";
import { listed } from "./model";
import { At } from "./parts";
import { SealIt, ValueField } from "./var-value";
import { folderOf, isOwn, lastChange, linkOf, openValue, pointing, pointsAt, runsOf, useNeighbours, useWrite, type Column, type Part, type Run, type Var, type Vars } from "./vars";
import { ago } from "./words";

/** What was typed and isn't saved, by name and environment. In this page's memory and nowhere else. */
export type Draft = { value: string; into?: string[]; /** Said by hand. */ seal?: boolean };
export type Drafts = { all: Readonly<Record<string, Draft>>; set: (key: string, draft: Draft | null) => void };
export const draftKey = (name: string, env: string) => `${name}@${env}`;

type Room = { of: Vars; v: Var; drafts: Drafts };
const names = (all: readonly Column[]) => listed(all.map((c) => c.name));

/** One variable: its values one at a time, what a change means, and how the app gets it. */
export function OneVar({ of, v, drafts, editing, edit, close }: Room & { editing?: string; edit: (env?: string) => void; close: () => void }) {
  const { desk, columns, service, id } = of;
  const { project, open } = desk;
  const { write, busy } = useWrite(of);
  const shown = useShown();
  const [copied, copy] = useCopied();
  const near = useNeighbours(desk, true).value;
  const links = useLinks(of);
  const folder = folderOf(id);
  const mine = columns.filter((c) => isOwn(v.cells[c.slug], folder));
  const may = mine.filter((c) => c.rights.deploy);
  const covered = columns.filter((c) => v.cells[c.slug] && !v.cells[c.slug]!.sealed && !v.cells[c.slug]!.reference && !c.rights.values);
  const users = pointing(near ?? [], service, v.name);
  const room = { of, v, drafts };

  const remove = async (from: readonly Column[]) => {
    const who = users.length ? ` ${listed(users.map((u) => u.name))} ${users.length === 1 ? "points" : "point"} at it and won't deploy without it.` : "";
    const templates = from.every((c) => v.cells[c.slug]!.reference !== undefined);
    if (!(await confirmAction(`Delete ${v.name} in ${names(from)}? ${service} runs without it from its next deploy.${who}${templates ? "" : " Its value is gone then."}`, { action: "Delete", danger: true }))) return;
    const ok = await write(
      from.map((c) => ({ env: c.slug, change: { unset: [v.name] }, ...(templates && { back: { set: { [v.name]: v.cells[c.slug]!.reference! } } }) })),
      { done: `Deleted ${v.name}. It goes with the next deploy`, failed: `Couldn't delete ${v.name}` },
    );
    if (ok && from.length === mine.length) close();
  };
  const seal = async () => {
    const at = may.filter((c) => !v.cells[c.slug]!.sealed);
    if (!(await confirmAction(`Seal ${v.name} in ${names(at)} for good? ${service} still runs with it, and nobody can open it again, you neither. It can be replaced.`, { action: "Seal it" }))) return;
    await write(at.map((c) => ({ env: c.slug, change: { seal: [v.name] } })), { done: `${v.name} is sealed`, failed: `Couldn't seal ${v.name}` });
  };
  /** Into the project's Secrets, in this service's own folder, with a pointer to it left here. */
  const movable = may.filter((c) => c.rights.values && c.store?.available && c.store.state === "apps" && v.cells[c.slug]!.source === "service" && !v.cells[c.slug]!.sealed);
  const move = async () => {
    if (!(await confirmAction(`Keep ${v.name} in Secrets? It gets a history there and can be rotated. ${service} goes on reading it.`, { action: "Move it" }))) return;
    const secrets = secretsApi(project.id);
    const parts: Part[] = [];
    try {
      for (const c of movable) {
        const value = await openValue(id, c.slug, v.name);
        await toDo(`Move ${v.name} to Secrets`, () => secrets.set(c.slug, v.name, { value, message: `moved from ${service}` }, folder));
        parts.push({ env: c.slug, change: { set: { [v.name]: `roll://${c.slug}${folder}/${v.name}` } } });
      }
    } catch (e) {
      noticeFailed(needsApproval(e) ? `${v.name} can't be moved from here` : `Couldn't move ${v.name}`, needsApproval(e) ? new Error("changes to these secrets wait for somebody's yes. Add it in Secrets first") : e);
      if (!parts.length) return;
    }
    await write(parts, { done: `${v.name} is kept in Secrets`, failed: `${v.name} is in Secrets, and ${service} still has its own copy` });
  };

  const link = v.from === "link" ? linkOf(of, v.name) : undefined;
  return (
    <Panel
      title={<code title={v.name}>{v.name}</code>}
      close={close}
      tools={
        <Menu>
          <MenuTrigger className="sk-button sk-icon" aria-label="More for this variable">
            {copied ? <Check /> : <Ellipsis />}
          </MenuTrigger>
          <MenuPopup align="end">
            <MenuItem onClick={() => copy(v.name)}>
              <Copy />
              Copy its name
            </MenuItem>
            <MenuItem onClick={() => copy(`\${{ ${service}.${v.name} }}`)}>
              <Copy />
              Copy for another service
            </MenuItem>
            {movable.length > 0 && (
              <MenuItem onClick={() => void move()}>
                <KeyRound />
                Keep it in Secrets
              </MenuItem>
            )}
            {may.some((c) => !v.cells[c.slug]!.sealed && v.cells[c.slug]!.source !== "secret") && (
              <MenuItem onClick={() => void seal()}>
                <Lock />
                Seal it for good
              </MenuItem>
            )}
            {may.length > 0 && <MenuSeparator />}
            {may.length > 1 &&
              may.map((c) => (
                <MenuItem key={c.slug} variant="destructive" onClick={() => void remove([c])}>
                  <Trash2 />
                  Delete in {c.name}
                </MenuItem>
              ))}
            {may.length > 0 && (
              <MenuItem variant="destructive" onClick={() => void remove(may)}>
                <Trash2 />
                {may.length > 1 ? "Delete everywhere" : mine.length > 1 ? `Delete in ${may[0].name}` : "Delete"}
              </MenuItem>
            )}
          </MenuPopup>
        </Menu>
      }
    >
      <div className="sk-scroll">
        <div className="sk-values">
          {runsOf(v, of).map((run) => (
            <Value key={run.envs[0].slug} room={room} run={run} shown={shown} editing={editing} edit={edit} close={close} users={users.map((u) => u.name)} />
          ))}
        </div>
        {covered.length > 0 && (
          <p className="sk-note">
            Only admins open values in {names(covered)}. <AskAdmins environment={{ name: covered[0].slug }} />
          </p>
        )}
        {link && isLost(link) && (
          <div className="ap-offer">
            <div>
              <small className="ap-stops">{whyLost(service)}</small>
            </div>
            {desk.rights.service && <Mend l={link} acts={links} />}
          </div>
        )}
        {link && !isLost(link) && (
          <p className="sk-note">
            It changes when the link does.{" "}
            <button type="button" className="ap-goto" onClick={() => open(`${link.kind}:${link.ref}`)}>
              Open {links.named(link)}
              <ArrowUpRight />
            </button>
          </p>
        )}
        {v.from === "secret" && (
          <p className="sk-note">
            Every service of {project.name} gets it.{" "}
            <button type="button" className="ap-goto" onClick={() => open("secrets", { item: "/" + v.name })}>
              Change it in Secrets
              <ArrowUpRight />
            </button>
          </p>
        )}
        {v.from === "roll" && <p className="sk-note">roll sets it at every deploy. One of your own with this name wins over it.</p>}
        {may.length > 0 && v.from === "own" && <How v={v} at={may} all={mine} write={write} busy={busy} />}
        {users.length > 0 && (
          <section>
            <h3>Also used by</h3>
            <div className="sk-users">
              {users.map((u) => (
                <span key={u.id}>
                  <Origin kind="service" size={16} />
                  {u.name}
                </span>
              ))}
            </div>
          </section>
        )}
      </div>
    </Panel>
  );
}

/** What a build may read and whether the app finds it as a file, the same wherever it's set unless somebody changed one alone. */
function How({ v, at, all, write, busy }: { v: Var; at: readonly Column[]; all: readonly Column[]; write: ReturnType<typeof useWrite>["write"]; busy: boolean }) {
  const cells = at.flatMap((c) => (v.cells[c.slug]?.source === "secret" ? [] : [[c, v.cells[c.slug]!] as const]));
  if (!cells.length) return null;
  const kept = cells.filter(([, c]) => c.runtime_only);
  const files = cells.filter(([, c]) => c.file);
  const path = files[0]?.[1].file;
  const part = at.length < all.length ? ` in ${names(at)}` : "";
  const put = (make: (on: (typeof cells)[number]) => [Part["change"], Part["change"]], done: string) =>
    void write(
      cells.map((c) => {
        const [change, back] = make(c);
        return { env: c[0].slug, change, back };
      }),
      { done: `${done}, from the next deploy`, failed: "Couldn't change it" },
    );
  const file = (to: string | null) => put(([, c]) => [{ files: { [v.name]: to } }, { files: { [v.name]: c.file ?? null } }], to ? `The app finds ${v.name} at ${to}` : `${v.name} is a variable again`);
  return (
    <section>
      <h3>How the app gets it{part}</h3>
      <Fact name="As">
        <Pick
          plain
          label="How the app gets it"
          value={path ? "file" : "variable"}
          options={[
            ["variable", "A variable"],
            ["file", "A file"],
          ]}
          onChange={(to) => file(to === "file" ? `/etc/secrets/${v.name.toLowerCase().replaceAll("_", "-")}` : null)}
        />
      </Fact>
      {path && (
        <Fact name="At">
          <TextField key={path} name="Where the file is" value={path} wrong={(p) => (/^\/(?!.*\.\.)(?!(proc|sys|dev)\/)./.test(p) ? undefined : "A full path, as /etc/secrets/key.json")} save={file} />
        </Fact>
      )}
      <Fact name="Builds can read it">
        <span className="ap-part">
          {kept.length > 0 && kept.length < cells.length && <small>Not in {names(kept.map(([c]) => c))}</small>}
          <Switch size="sm" aria-label="Builds can read it" disabled={busy} checked={kept.length < cells.length} onCheckedChange={(on) => put(([, c]) => [{ runtime_only: { [v.name]: !on } }, { runtime_only: { [v.name]: !!c.runtime_only } }], on ? `Builds can read ${v.name}` : `Only the running app reads ${v.name}`)} />
        </span>
      </Fact>
    </section>
  );
}

function Value({ room, run, shown, editing, edit, close, users }: { room: Room; run: Run; shown: OneShown; editing?: string; edit: (env?: string) => void; close: () => void; users: readonly string[] }) {
  const { of, v, drafts } = room;
  const { id, columns, service, desk } = of;
  const { write, busy } = useWrite(of);
  const named = useLinkNamed();
  const { cell, envs } = run;
  const key = envs[0].slug;
  const where = names(envs);
  const at = draftKey(v.name, key);
  const draft = drafts.all[at];
  const folder = folderOf(id);
  const own = isOwn(cell, folder);
  // One of the project's or of a link can be set here too, and then this service's wins.
  const may = envs.filter((c) => c.rights.deploy);
  const canEdit = may.length > 0 && (own || !cell || cell.source !== "roll");
  const open = canEdit && ((!!editing && envs.some((c) => c.slug === editing)) || !!draft?.value);
  const value = draft?.value ?? "";
  const chosen = draft?.into ?? (cell && own ? may.map((c) => c.slug) : editing && may.some((c) => c.slug === editing) ? [editing] : may.map((c) => c.slug));
  const again = useRef<HTMLButtonElement>(null);
  const form = useRef<HTMLFormElement>(null);
  const [asking, setAsking] = useState(false);
  const opens = !!cell && !cell.sealed && envs.at(-1)!.rights.values && !(cell.source === "link" && isLost(linkOf(of, v.name)));
  const load = () => openValue(id, envs.at(-1)!.slug, v.name);
  const others = columns.filter((c) => isOwn(v.cells[c.slug], folder));
  const donor = own ? undefined : others.find((c) => c.rights.values && !v.cells[c.slug]!.sealed);
  const mine = useMemo(() => of.vars.filter((x) => x.from === "own" && x.name !== v.name).map((x) => x.name), [of.vars, v.name]);

  const put = (d: Partial<Draft>) => drafts.set(at, { value, into: draft?.into, seal: draft?.seal, ...d });
  const stop = () => {
    drafts.set(at, null);
    edit(undefined);
  };
  // Back to the button that opened it, before anything else takes the focus.
  const was = useRef(open);
  useLayoutEffect(() => {
    if (was.current && !open) again.current?.focus({ preventScroll: true });
    was.current = open;
  }, [open]);
  /** What it's like elsewhere, it's like here: a file, kept from builds, sealed. A secret's name is sealed where it's new, too. */
  const like = others.map((c) => v.cells[c.slug]!);
  const fresh = chosen.filter((env) => !isOwn(v.cells[env], folder));
  const seal = draft?.seal ?? (looksSecret(v.name) || like.some((c) => c.sealed));
  const extras = (): Part["change"] => ({
    ...(seal && { seal: [v.name] }),
    ...(like.some((c) => c.file) && { files: { [v.name]: like.find((c) => c.file)!.file! } }),
    ...(like.some((c) => c.runtime_only) && { runtime_only: { [v.name]: true } }),
  });
  const save = async () => {
    if (!value || !chosen.length || busy) return;
    const parts = chosen.map((env): Part => {
      const was = v.cells[env];
      const mine = isOwn(was, folder);
      const back = !mine ? { unset: [v.name] } : was!.reference !== undefined ? { set: { [v.name]: was!.reference } } : undefined;
      return { env, change: { set: { [v.name]: value }, ...(!mine && extras()) }, back };
    });
    const ok = await write(parts, { done: `Saved ${v.name} in ${names(columns.filter((c) => chosen.includes(c.slug)))}. ${takes(of, chosen, [])}`, failed: `Couldn't save ${v.name}` });
    // What was typed stays when it didn't work.
    if (ok) stop();
  };
  const same = async () => {
    const ok = await write(chosen.map((env) => ({ env, change: { copy_from: donor!.slug, copy: [v.name], ...extras() }, back: { unset: [v.name] } })), { done: `${v.name} in ${names(columns.filter((c) => chosen.includes(c.slug)))} is ${donor!.name}'s now. ${takes(of, chosen, [])}`, failed: `Couldn't use ${donor!.name}'s` });
    if (ok) stop();
  };
  const reveal = () => {
    if (shown.now?.at === key) return shown.hide();
    setAsking(true);
    load().then((text) => shown.show(key, text), (e) => noticeFailed("Couldn't open it", e)).finally(() => setAsking(false));
  };

  if (cell === undefined)
    return (
      <div className="sk-value">
        <div className="sk-value-row">
          <div>
            <strong>{where}</strong>
            <span className="sk-quiet">You can't look here</span>
          </div>
        </div>
      </div>
    );
  const last = own ? lastChange(of, v.name, envs.map((c) => c.slug)) : undefined;
  const point = cell?.reference !== undefined ? pointsAt(cell.reference) : undefined;
  const link = cell?.source === "link" ? linkOf(of, v.name) : undefined;
  const on = shown.now?.at === key;
  const replaces = own && cell!.reference === undefined && chosen.some((e) => isOwn(v.cells[e], folder));
  return (
    <div className="sk-value" data-open={open || undefined}>
      <div className="sk-value-row">
        <div>
          <strong>{where}</strong>
          {!cell ? (
            <span className="sk-quiet">Not set</span>
          ) : point ? (
            <span className="sk-from">
              {point.service && <Origin kind="service" />}
              {point.service ? `${point.service}'s ${point.name}` : `The same as ${point.name}`}
            </span>
          ) : cell.reference !== undefined ? (
            <code className="ap-template">{cell.reference}</code>
          ) : cell.sealed ? (
            <span className="sk-from">
              <Lock width={12} height={12} />
              Sealed
              <small>{service} runs with it, nobody can open it</small>
            </span>
          ) : link ? (
            <span className="sk-from">
              <Origin kind={link.kind} />
              {named(link)}
            </span>
          ) : cell.masked ? (
            <span className="sk-dots" aria-label="Covered">
              ••••••••••••
            </span>
          ) : (
            <span className="sk-quiet">Empty</span>
          )}
          {last && (
            <small className="ap-last">
              {last.who.name ? `${last.who.me ? "You" : last.who.name} ${last.sealed ? "sealed" : "changed"} it` : last.sealed ? "Sealed" : "Changed"} <At ms={last.at}>{ago(last.at)}</At>
            </small>
          )}
        </div>
        {!open && (
          <>
            {opens && cell.masked && (
              <>
                <button type="button" className="sk-button sk-icon" disabled={asking} title={on ? "Hide" : "Show"} aria-label={`${on ? "Hide" : "Show"} the value in ${where}`} onClick={reveal}>
                  {on ? <EyeOff /> : <Eye />}
                </button>
                <CopyValue label={`Copy the value in ${where}`} load={load} />
              </>
            )}
            {canEdit && (own || !cell) && (
              <button type="button" ref={again} className={cell ? "sk-button sk-icon" : "sk-button sk-outline"} title={cell ? "Change" : undefined} aria-label={(cell ? "Change the value in " : "Add a value in ") + where} onClick={() => edit(may[0].slug)}>
                {cell ? <Pencil /> : <Plus />}
                {!cell && "Add"}
              </button>
            )}
            {canEdit && cell && !own && (
              <button type="button" ref={again} className="sk-button sk-outline" title={`Only for ${service}. It wins over this one`} onClick={() => edit(may[0].slug)}>
                Use another
              </button>
            )}
          </>
        )}
      </div>
      <ShownValue
        of={shown}
        at={key}
        says={
          <span>
            Recorded in{" "}
            <button type="button" className="ap-seen" onClick={() => desk.go({ place: "deployments", env: envs[0].slug === desk.main ? null : envs[0].slug, show: "all", item: null })}>
              what happened
            </button>
          </span>
        }
      />
      {open && (
        <form
          ref={form}
          className="sk-change"
          onKeyDown={(e) => {
            if (e.key !== "Escape" || e.defaultPrevented) return;
            e.preventDefault();
            e.stopPropagation();
            // What was typed is only dropped by Cancel: the list says it isn't saved.
            if (value) close();
            else stop();
          }}
          onSubmit={(e) => {
            e.preventDefault();
            void save();
          }}
        >
          <ValueField desk={desk} own={mine} auto value={value} set={(value) => put({ value })} label={"New value in " + where} placeholder={cell?.reference ?? "New value"} enter={() => void save()} />
          {may.length > 1 && <Chips label="Where" of={may} on={chosen} set={(into) => put({ into })} />}
          {fresh.length > 0 && (
            <SealIt on={seal} set={(seal) => put({ seal })} service={service}>
              it for good{fresh.length < chosen.length && ` in ${names(columns.filter((c) => fresh.includes(c.slug)))}`}
            </SealIt>
          )}
          <p className="sk-takes">
            {takes(of, chosen, users)}
            {replaces && ". The old value is gone then, only rolling back brings it back"}
          </p>
          <div className="sk-actions">
            {donor && !value && (
              <button type="button" className="sk-button sk-start" disabled={busy || !chosen.length} onClick={() => void same()}>
                Use {donor.name}'s
              </button>
            )}
            <button type="button" className="sk-button" onClick={stop}>
              Cancel
            </button>
            <button type="submit" className="sk-button sk-primary" disabled={!value || !chosen.length || busy}>
              {busy ? "Saving…" : replaces ? "Replace it" : "Save"}
            </button>
          </div>
        </form>
      )}
    </div>
  );
}

/** What a save in these environments sets off, by name: nothing restarts by itself, unless somebody turned that on for Secrets. */
export function takes(of: Vars, envs: readonly string[], users: readonly string[], many = false): string {
  const it = many ? "them" : "it";
  const at = of.columns.filter((c) => envs.includes(c.slug));
  const follows = at.filter((c) => (c.store?.state === "folder" || c.store?.state === "moved") && c.env.redeploy_on_secrets && c.env.active);
  const waits = at.filter((c) => !follows.includes(c));
  const more = at.length > 1 && follows.length > 0;
  return [
    follows.length > 0 && `${of.service} deploys again with ${it}${more ? ` in ${names(follows)}` : ""} by itself`,
    waits.length > 0 && `${of.service} takes ${it} with its next deploy${more ? ` in ${names(waits)}` : ""}`,
    users.length > 0 && `${listed([...users])} ${users.length === 1 ? "uses" : "use"} it too, and ${users.length === 1 ? "takes it with its" : "take it with their"} own next deploy`,
  ]
    .filter(Boolean)
    .join(". ");
}
