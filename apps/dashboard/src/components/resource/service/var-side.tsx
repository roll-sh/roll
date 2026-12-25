import { useState } from "react";
import { ArrowUpRight, Ellipsis, KeyRound, RotateCw, Unlink } from "lucide-react";
import { Menu, MenuItem, MenuPopup, MenuTrigger } from "@/components/agents/ui/menu";
import { confirmAction } from "@/components/confirm-dialog";
import { appsApi } from "@/lib/apps-api";
import { unlessHeld } from "@/lib/held-key";
import { useKnown } from "@/lib/known";
import { filesSaid, LINKABLE, type FileAccess } from "@/lib/linkable";
import { noticeFailed, showNotice } from "@/lib/notice";
import { toDo } from "@/lib/reauth";
import { ApiError } from "@/lib/roll-api";
import type { RoleRules } from "@/lib/workspace-api";
import { KIND_LABEL, resourceKey, type ResourceView } from "@/lib/workspace-resources";
import { useWorkspace } from "@/lib/workspace-store";
import { AccessOf, AccessPick } from "../link-access";
import { dateAt } from "../trace";
import { Origin, useNamed } from "../values";
import { isLost, Mend, some, useLends, useLinks, whyLost } from "./links";
import { comingOf, listed, noticesOf, runsNext, under } from "./model";
import { pastStop } from "./stopped";
import { useWrite, type Column, type Vars } from "./vars";
import { doing, sentence } from "./words";

type Props = { of: Vars; pick: (name: string) => void };
/** Beside the list while nothing's opened: what waits for a deploy, what gives it variables, and where they're kept. */
export function Side({ of, pick, but }: Props & { /** The list says it for this one. */ but?: string }) {
  /** On its way. It takes them with it when it starts, so one that's starting may have them or not. */
  const going = (slug: string) => {
    const d = of.desk.app.service.value?.environments.find((e) => e.name === slug)?.latest;
    return d && under(d) ? d.status : undefined;
  };
  return (
    <div className="ap-rest">
      {of.columns.map((c) => <Withheld key={c.slug} of={of} at={c} />)}
      {of.columns.map((c) => <SaveAgain key={c.slug} of={of} at={c} pick={pick} />)}
      {of.columns.map((c) => c.slug !== but && c.env.needs_deploy && c.env.active && going(c.slug) !== "deploying" && <Waits key={c.slug} of={of} at={c} pick={pick} going={!!going(c.slug)} />)}
      <Links of={of} />
      <Offers of={of} />
      <Kept of={of} />
    </div>
  );
}

/** The project has secrets and none of them get here, or one of them takes the place of a link's. */
function Withheld({ of, at }: { of: Vars; at: Column }) {
  const { act, app } = of.desk;
  const { withheld, replaced } = noticesOf({ notices: [...(at.store?.withheld ? [at.store.withheld] : []), ...(at.env.notices ?? [])] });
  const here = of.columns.length > 1 ? ` in ${at.name}` : "";
  return (
    <>
      {withheld && (
        <section className="ap-urgent">
          <h2>{here ? `${at.name} gets none of the project's Secrets` : "It gets none of the project's Secrets"}</h2>
          <p className="sk-note">{withheld.deploy ? "It's from before roll kept which project a service belongs to. Deploy it once and it gets them." + runsNext(of.pending.value?.[at.slug]) : sentence(withheld.why).replace(/\.?$/, ".")}</p>
          {withheld.deploy && at.env.active && at.rights.deploy && at.slug === app.name && (
            <button type="button" className="sk-button sk-outline ap-go" disabled={!!app.acting} title="The same version again. No build, so it takes seconds" onClick={() => void act.again()}>
              {app.acting === "again" ? "One moment…" : "Deploy it"}
            </button>
          )}
        </section>
      )}
      {replaced.length > 0 && (
        <section>
          <h2>Secrets win over links{here}</h2>
          {replaced.map((n) => (
            <p className="sk-note" key={n}>
              {n.replace("the project's secrets", "the project's Secrets").replace(/\.?$/, ".")}
            </p>
          ))}
        </section>
      )}
    </>
  );
}

/** They point at a secret from before roll kept who pointed them there. Saved again, they're whoever's who saves them. */
function SaveAgain({ of, at, pick }: Props & { at: Column }) {
  const { write, busy } = useWrite(of);
  const { resave } = noticesOf(at.env);
  if (!resave.length) return null;
  const them = resave.length === 1 ? "it" : "them";
  const save = () => write([{ env: at.slug, change: { set: Object.fromEntries(resave.map((r) => [r.name, r.ref])) } }], { done: `Saved. ${of.service} reads ${them} as you from its next deploy`, failed: `Couldn't save ${them} again` });
  return (
    <section className="ap-urgent">
      <h2>To save again{of.columns.length > 1 && ` in ${at.name}`}</h2>
      {resave.map((r) => (
        <div className="ap-fix" key={r.name}>
          <i />
          <div>
            <button type="button" onClick={() => pick(r.name)}>
              <code title={r.name}>{r.name}</code>
            </button>
            <p>{`${r.ended ? "Not read since" : "Read until"} ${dateAt(r.day / 1000)}`}</p>
          </div>
        </div>
      ))}
      <p className="sk-note">{`${resave.length === 1 ? "It points" : "They point"} at the project's Secrets, from before roll kept who chose ${them}.${at.rights.deploy ? "" : " Somebody who may open the secret has to save " + them + " again."}`}</p>
      {at.rights.deploy && (
        <button type="button" className="sk-button sk-outline ap-go" disabled={busy} title="Nothing about them changes. roll asks whether you may open what they point at" onClick={() => void save()}>
          {busy ? "One moment…" : `Save ${them} again`}
        </button>
      )}
    </section>
  );
}

/** What was saved and doesn't run yet. */
function Waits({ of, at, pick, going }: Props & { at: Column; /** A deploy that hasn't started takes them. */ going: boolean }) {
  const { app } = of.desk;
  const p = of.pending.value?.[at.slug];
  const v = p?.variables;
  const next = runsNext(p), taker = comingOf(p?.code);
  const rows = [...(v?.changed ?? []).map((n) => [n, "Has a new value"]), ...(v?.added ?? []).map((n) => [n, "New"]), ...(v?.removed ?? []).map((n) => [n, "Deleted"])];
  const more = [p?.secrets && "the project's Secrets", !!p?.run.length && `${p.run.length} ${p.run.length === 1 ? "setting" : "settings"}`].filter((x): x is string => !!x);
  const again = async () => {
    const past = await pastStop(at.env, at.rights);
    if (past === undefined) return;
    await app.act("again", "Couldn't deploy", () => appsApi.redeploy(app.id, at.slug, {}, past));
    of.changed();
  };
  // Settings alone are the overview's to say.
  if (!p || (!rows.length && !p.secrets)) return null;
  return (
    <section className="ap-urgent">
      <h2>{going ? "Goes live with the next version" : "Waits for a deploy"}{of.columns.length > 1 && ` in ${at.name}`}</h2>
      {rows.slice(0, 6).map(([name, says]) => (
        <div className="ap-fix" key={name}>
          <i />
          <div>
            {says === "Deleted" ? (
              <code title={name}>{name}</code>
            ) : (
              <button type="button" onClick={() => pick(name)}>
                <code title={name}>{name}</code>
              </button>
            )}
            <p>{says}</p>
          </div>
        </div>
      ))}
      {(rows.length > 6 || more.length > 0) && <p className="sk-note">{listed([...(rows.length > 6 ? [`${rows.length - 6} more`] : []), ...more]).replace(/^./, (c) => c.toUpperCase())}{rows.length > 0 && more.length > 0 ? " too" : ""}</p>}
      {going && <p className="sk-note">{taker ? `${taker.name.replace(/^t/, "T")} is ${taker.is}.` : "It's on its way."}</p>}
      {!going && at.rights.deploy && next && <p className="sk-note">{next.trim()}</p>}
      {!going && at.rights.deploy && (
        <button type="button" className="sk-button sk-outline ap-go" disabled={!!app.acting} title={next ? undefined : "The same version again with these. No build, so it takes seconds"} onClick={() => void again()}>
          {app.acting === "again" ? "One moment…" : rows.length + more.length === 1 ? "Deploy it" : "Deploy them"}
        </button>
      )}
    </section>
  );
}

/** What it uses, and the names that come with it. */
function Links({ of }: { of: Vars }) {
  const { desk, service } = of;
  const { app, rights, open, project } = desk;
  const acts = useLinks(of);
  const { named, busy } = acts;
  const links = of.links.value ?? [];
  if (of.links.error && !of.links.value) return <p className="sk-quiet">Couldn't read what it's linked to. This page tries again by itself.</p>;
  if (!links.length) return null;
  const placed = new Set(project.resources.map((r) => resourceKey(r)));
  return (
    <section>
      <h2>Given by what it uses</h2>
      {links.map((l) => {
        const key = `${l.kind}:${l.ref}`;
        return (
          <div className="ap-offer" key={key}>
            <Origin kind={l.kind} size={22} />
            <div>
              <b>{named(l)}</b>
              {l.vars.length > 0 && <p title={l.vars.join(", ")}>{some(l.vars)}</p>}
              {isLost(l) && <small className="ap-stops">{whyLost(service)}</small>}
              {l.kind === "bucket" && !isLost(l) && (
                <div className="ap-does">
                  <AccessOf app={{ id: of.id, name: service }} bucket={l.ref} access={l.access} project={project} may={rights.service} changed={of.changed} />
                </div>
              )}
              {!!l.revoking && <small className="sk-quiet">Its old login ends once nothing uses it</small>}
            </div>
            {isLost(l) && rights.service && <Mend l={l} acts={acts} />}
            <Menu>
              <MenuTrigger className="sk-button sk-icon ap-shown" disabled={busy} aria-label={`More for ${named(l)}`}>
                <Ellipsis />
              </MenuTrigger>
              <MenuPopup align="end">
                {placed.has(key) && (
                  <MenuItem onClick={() => open(key)}>
                    <ArrowUpRight />
                    Open {named(l)}
                  </MenuItem>
                )}
                {rights.service && l.rotates && !isLost(l) && (
                  <MenuItem disabled={!!app.acting} onClick={() => void acts.rotate(l)}>
                    <RotateCw />
                    Make a new login
                  </MenuItem>
                )}
                {rights.service && (
                  <MenuItem variant="destructive" onClick={() => void acts.unlink(l)}>
                    <Unlink />
                    Unlink
                  </MenuItem>
                )}
              </MenuPopup>
            </Menu>
          </div>
        );
      })}
    </section>
  );
}

/** What a service linked to a Tasks server may do there, said before and after. */
const mayIn = (server: string) => `It can start and stop its own work, listen to every event sent to ${server}, and take from every queue there`;

/** What's in the project and not linked: one click, and the app finds it. */
function Offers({ of }: { of: Vars }) {
  const { desk, id, service } = of;
  const { inventory } = useWorkspace();
  const { said, known, lends } = useLends(desk);
  // Until this roll opens Tasks to a project's people, a service gets a full key.
  const small = useKnown<RoleRules>("/v1/workspace/roles").value?.products.includes("tasks");
  const [busy, setBusy] = useState("");
  const [all, setAll] = useState(false);
  /** What's asked before one is linked: what the app may do in a bucket, and a word in front of each name where another link has them or somebody wants others. */
  const [asking, ask] = useState<{ key: string; prefix?: string; why?: string }>();
  const [way, setWay] = useState<FileAccess>("read");
  if (!desk.rights.service || !of.links.value) return null;
  const linked = new Set(of.links.value.map((l) => `${l.kind}:${l.ref}`));
  const offered = desk.project.resources
    .filter((r) => LINKABLE[r.kind] && !(r.kind === "service" && r.ref === id) && !linked.has(`${LINKABLE[r.kind]}:${r.ref}`))
    .map((r) => inventory.get(resourceKey(r)))
    .filter((v): v is ResourceView => !!v && v.state !== "missing");
  if (!offered.length) return null;
  const rows = offered.filter((v) => lends(v.kind, v.ref));
  const kept = said ? offered.filter((v) => !lends(v.kind, v.ref)) : [];
  const [files, logins] = [kept.filter((v) => v.kind === "bucket"), kept.filter((v) => v.kind !== "bucket")].map((all) => all.map((v) => v.name));

  const begin = (v: ResourceView, prefix?: string) => {
    setWay("read");
    ask({ key: resourceKey(v), prefix });
  };
  const inFront = (v: ResourceView) => v.name.toUpperCase().replace(/[^A-Z0-9]+/g, "_");
  const link = async (v: ResourceView, prefix?: string) => {
    const kind = LINKABLE[v.kind]!;
    const key = resourceKey(v);
    setBusy(key);
    try {
      const l = await toDo(`Link ${v.name} to ${service}`, () => appsApi.link(id, kind, v.ref, prefix || undefined, undefined, known && kind === "bucket" ? way : undefined));
      ask(undefined);
      await of.changed();
      showNotice({
        text: `Linked ${v.name}. ${service} finds ${some(l.vars)} from its next deploy${v.kind === "tasks" ? `. ${mayIn(v.name)}` : v.kind === "bucket" ? `. ${filesSaid(service, v.name, known ? way : undefined).slice(0, -1)}` : ""}`,
        action: { label: "Undo", run: () => void appsApi.unlink(id, kind, v.ref).then(of.changed, (e) => noticeFailed("Couldn't undo it", e)) },
      });
    } catch (e) {
      if (e instanceof ApiError && e.status === 409 && !prefix) ask({ key, prefix: inFront(v), why: "Something else gives one of its names already." });
      else noticeFailed(`Couldn't link ${v.name}`, e);
    }
    setBusy("");
  };
  const shown = all ? rows : rows.slice(0, 4);
  return (
    <section>
      <h2>Not linked yet</h2>
      {shown.map((v) => {
        const key = resourceKey(v);
        const asked = asking?.key === key ? asking : undefined;
        /** A bucket is linked to be read, unless somebody says more. */
        const picks = v.kind === "bucket" && known;
        return (
          <div key={key}>
            <div className="ap-offer">
              <Origin kind={v.kind} size={22} />
              <div>
                <b>{v.name}</b>
              </div>
              {!asked && (
                <>
                  <button type="button" className="sk-button ap-hover" title="Puts a word in front of its variables' names" onClick={() => begin(v, inFront(v))}>
                    Other names
                  </button>
                  <button type="button" className="sk-button sk-outline" disabled={!!busy} onClick={() => (picks ? begin(v) : void link(v))}>
                    {busy === key ? "Linking…" : "Link"}
                  </button>
                </>
              )}
            </div>
            {v.kind === "tasks" && small && <p className="ap-means">{`${mayIn(v.name)}.`}</p>}
            {v.kind === "bucket" && !known && <p className="ap-means">{filesSaid(service, v.name)}</p>}
            {asked && (
              <form
                className="sk-box ap-prefix"
                onKeyDown={(e) => {
                  unlessHeld(e);
                  if (e.key !== "Escape") return;
                  e.preventDefault();
                  e.stopPropagation();
                  ask(undefined);
                }}
                onSubmit={(e) => {
                  e.preventDefault();
                  void link(v, asked.prefix);
                }}
              >
                {picks && <AccessPick value={way} set={setWay} may={lends("bucket", v.ref, "write")} project={desk.project} />}
                {asked.prefix !== undefined && (
                  <>
                    <p>{asked.why} In front of each name:</p>
                    <span className="sk-typed">
                      <input autoFocus aria-label="In front of each name" value={asked.prefix} spellCheck={false} autoComplete="off" onChange={(e) => ask({ ...asked, prefix: e.target.value.toUpperCase().replace(/[^A-Z0-9_]/g, "_") })} />
                      <i>_</i>
                    </span>
                  </>
                )}
                <div className="sk-actions">
                  <button type="button" className="sk-button" onClick={() => ask(undefined)}>
                    Cancel
                  </button>
                  <button type="submit" className="sk-button sk-primary" autoFocus={asked.prefix === undefined} disabled={asked.prefix === "" || !!busy}>
                    {busy === key ? "Linking…" : "Link"}
                  </button>
                </div>
              </form>
            )}
          </div>
        );
      })}
      {rows.length > 4 && (
        <button type="button" className="sk-button sk-more" aria-expanded={all} onClick={() => setAll(!all)}>
          {all ? "Show less" : `${rows.length - 4} more`}
        </button>
      )}
      {logins.length > 0 && <p className="sk-note">{`An admin has to link ${some(logins)}: ${logins.length === 1 ? "its password goes" : "their passwords go"} with it.`}</p>}
      {files.length > 0 && <p className="sk-note">{`An admin has to link ${some(files)}: ${service} could read${known ? "" : ", write and delete"} ${files.length === 1 ? "its" : "their"} files.`}</p>}
    </section>
  );
}

/** With the service, or in its own folder of the project's Secrets, where each value has a history. */
function Kept({ of }: { of: Vars }) {
  const { desk, id, service } = of;
  const [busy, setBusy] = useState(false);
  const own = of.vars.some((v) => v.from === "own");
  const inside = of.columns.filter((c) => c.store?.state === "moved" || c.store?.state === "folder");
  const asked = of.columns.filter((c) => c.store?.state === "requested");
  const can = of.columns.filter((c) => c.store?.state === "apps" && c.store.available && c.rights.deploy);
  const names = (all: Column[]) => listed(all.map((c) => c.name));
  const move = async () => {
    if (!(await confirmAction(`Keep ${service}'s variables in Secrets? There each one has a history, can be rotated and is checked for leaks. ${service} goes on reading them, and you still change them here.`, { action: "Move them" }))) return;
    setBusy(true);
    const says: string[] = [];
    try {
      for (const c of can) {
        const r = await toDo(`Keep ${c.name}'s variables in Secrets`, () => appsApi.moveVariables(id, c.slug));
        const stay = r.kept?.length ? `. ${listed(r.kept.map((k) => k.name))} ${r.kept.length === 1 ? "stays" : "stay"} with ${service}` : "";
        says.push(r.state === "requested" ? `${c.name} waits for somebody's yes in Secrets` : r.state === "declined" || r.state === "apps" ? `${c.name} stays as it is${r.refused || r.message ? `: ${r.refused ?? r.message}` : ""}` : `${c.name} is in Secrets${stay}`);
      }
      showNotice({ text: says.join(". ") });
    } catch (e) {
      noticeFailed([...says, "Couldn't move them"].join(". "), e);
    }
    await of.changed();
    setBusy(false);
  };
  if (!inside.length && !asked.length && !(can.length && own)) return null;
  const folder = () => desk.open("secrets", { folder: `services/${id}` });
  return (
    <section>
      <h2>Where they're kept</h2>
      {inside.length > 0 && (
        <p className="sk-note">
          In the project's Secrets{of.columns.length > inside.length && ` for ${names(inside)}`}, in this service's own folder.{" "}
          <button type="button" className="ap-goto" onClick={folder}>
            Open it
            <ArrowUpRight />
          </button>
        </p>
      )}
      {asked.length > 0 && (
        <p className="sk-note">
          Moving {names(asked)} to Secrets waits for somebody's yes.{" "}
          <button type="button" className="ap-goto" onClick={folder}>
            See it there
            <ArrowUpRight />
          </button>
        </p>
      )}
      {can.length > 0 && own && (
        <div className="ap-offer">
          <span className="ap-key">
            <KeyRound />
          </span>
          <div>
            <b>With this service</b>
            <p className="ap-plain">In Secrets each has a history</p>
          </div>
          <button type="button" className="sk-button sk-outline" disabled={busy} onClick={() => void move()}>
            {busy ? "Moving…" : "Move them"}
          </button>
        </div>
      )}
    </section>
  );
}
