import { useState } from "react";
import { Link2 } from "lucide-react";
import { Picker, type PickerOption } from "@/components/agents/ui/picker";
import { Switch } from "@/components/agents/ui/switch";
import { confirmAction } from "@/components/confirm-dialog";
import { Portrait } from "@/components/repo/avatar";
import { actorOptions, usePeople } from "@/components/secrets/people";
import { openEnvironment } from "@/components/workspace/environment-open";
import { openTeam, useProjectPeople } from "@/components/workspace/team";
import { useKnown } from "@/lib/known";
import { noticeFailed, showNotice } from "@/lib/notice";
import { toDo } from "@/lib/reauth";
import { ENV_SLUG, LABEL_PART, SecretsError, type DeletedProject, type Environment, type EnvironmentBreak, type EnvironmentDeletion, type FolderPolicy } from "@/lib/secrets-api";
import { deletedProjects, recoverEnvironment } from "@/lib/secrets-home";
import { agoMs, untilMs } from "@/lib/time";
import { usePageAddress } from "../address";
import { AddButton, AddLine, Amount, DeleteForGood, Folded, Line, Lines, Pick, Setting, TextField } from "../settings";
import { useReach } from "../who-can";
import { approversOf, useEverybody, useWhoCould } from "./approvers";
import { fillsFrom, read, type Project } from "./data";
import { Cancel, Form, Reading, withOwn, type Desk } from "./settings-desk";
import { ByThemselves } from "./settings-lasting";
import { useHasApps } from "./used";
import { useWho } from "./who";
import { listed, many, renaming } from "./words";

const approvals = (n: number) => (n ? many(n, "approval") : "No approval");
const says = (e: Environment) => (e.protected ? `Protected, ${e.approvals ? many(e.approvals, "approval") : "no approval"}` : "Not protected");
const empty = (of: Project, e: Environment) => !!of.grids.value && !of.half && !of.secrets.some((s) => s.cells[e.slug]);
const slugOf = (name: string) => name.trim().toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-+|-+$/g, "").slice(0, 32);
const SLUG = "Small letters, digits and -, up to 32 of them";

export function Environments({ desk }: { desk: Desk }) {
  const { of, can, api, kept, project } = desk;
  const { asked } = usePageAddress();
  const apps = useHasApps(project);
  if (!can.manage)
    return (
      <Setting>
        <Lines>
          {of.envs.map((e) => (
            <Line key={e.slug}>
              <b>{e.name}</b>
              <code>{e.slug}</code>
              <span className="ls-gap" />
              <span>{says(e)}</span>
            </Line>
          ))}
        </Lines>
      </Setting>
    );
  const add = (name: string) =>
    void kept.save(
      async () => {
        await api.createEnvironment({ slug: slugOf(name), name });
        of.changed();
      },
      { say: `Made ${name}`, undo: () => api.deleteEnvironment(slugOf(name)).then(of.changed) },
    );
  return (
    <>
      {of.envs.map((e) => (
        <Folded key={e.id} asked={asked.env === e.slug} title={e.name} says={`${says(e)}${empty(of, e) ? ", nothing in it yet" : ""}`}>
          <One desk={desk} e={e} />
        </Folded>
      ))}
      <Previews desk={desk} />
      <div className="sk-adds">
        <AddLine
          hint="Its name, like QA"
          add={add}
          check={(v) => {
            const slug = slugOf(v);
            if (!ENV_SLUG.test(slug)) return "It needs a letter or a digit";
            if (v.length > 48) return "Up to 48 letters";
            return of.overview.value!.environments.some((e) => e.slug === slug) ? `${project.name} has a ${slug} already` : undefined;
          }}
        >
          New environment, only for values
        </AddLine>
        {apps && <AddButton onClick={() => openEnvironment()}>New environment, with the apps</AddButton>}
      </div>
      <Deleted desk={desk} />
    </>
  );
}

const roles: PickerOption[] = [
  { id: "role:admin", label: "Admins and owners", group: "Roles" },
  { id: "role:owner", label: "Owners", group: "Roles" },
];
/** People and roles, by name; nobody named is every admin. Only an admin there counts, so nobody else is offered. */
function Who({ project, label, env, value, onChange }: { project: string; label: string; env: string; value: readonly string[]; onChange: (who: string[]) => void }) {
  const { dir, me } = usePeople();
  const admins = useEverybody(project)?.flatMap((p) => (approversOf([p], env).length ? [p.user] : []));
  const people = actorOptions(dir, me).filter((o) => o.group === "People" && (!admins || admins.includes(o.id) || value.includes(o.id)));
  return (
    <Picker
      className="sk-by"
      multiple
      label={label}
      placeholder="Any admin"
      searchPlaceholder="Find somebody"
      value={value}
      onChange={onChange}
      options={[...roles, ...people.map((o) => ({ ...o, icon: <Portrait name={o.label.replace(/ \(you\)$/, "")} size={18} /> }))]}
    />
  );
}

const nth = ["First", "Second", "Third", "Fourth", "Fifth", "Sixth"];
const standing = (i: number, others: readonly Environment[]) => (i ? `${nth[i] ?? `Number ${i + 1}`}, after ${others[i - 1].name}` : nth[0]);

type Policy = Parameters<Desk["api"]["policy"]>[1];
function One({ desk, e }: { desk: Desk; e: Environment }) {
  const { of, api, project, change, showEnv, show } = desk;
  const { asked, go } = usePageAddress();
  const source = empty(of, e) ? fillsFrom(of, e) : undefined;
  // Who can open its values follows from this, also once it's undone.
  const seeing = [useReach("reveal", e.slug).again, useReach("reveal").again];
  /** Everything it has is sent along: what's left out of it would be taken away. */
  const policy = (to: Partial<Policy>, say?: string) => {
    const now: Policy = { protected: e.protected, approvals: e.approvals, approvers: e.approvers };
    const was = Object.fromEntries(Object.keys(to).map((k) => [k, e[k as keyof Environment] ?? null])) as Partial<Policy>;
    change<Partial<Policy>>((x) => showEnv(e.slug, x as Partial<Environment>), (x) => toDo(`Change what holds for ${e.name}`, () => api.policy(e.slug, { ...now, ...x })).then(() => void seeing.forEach((again) => void again())), to, was, say);
  };
  const could = useWhoCould(project.id);
  const yes = could(e.slug, e.approvers);
  /** The most approvals a change can get here. What nobody could give isn't offered. */
  const most = yes?.most ?? 3;
  const named = (approvers: string[]) => {
    if ((could(e.slug, approvers)?.most ?? 3) >= e.approvals) return policy({ approvers });
    showNotice({ text: `A change in ${e.name} needs ${many(e.approvals, "approval")}, and nobody approves their own. Name somebody else too`, error: true });
  };
  const protect = async (on: boolean) => {
    if (on) return policy({ protected: true, approvals: Math.max(1, e.approvals) }, `${e.name} is protected`);
    if (!(await confirmAction(`Stop protecting ${e.name}? ${letIn()}`, { action: "Stop protecting it", danger: false }))) return;
    // What ends with it is named, so Undo brings it back.
    policy({ protected: false, approvals: 0, ...(e.step_up && { step_up: false }), ...(e.reveal_approval && { reveal_approval: false, lasting_days: null }) }, `${e.name} isn't protected any more`);
  };
  const { people, unseen } = useProjectPeople(project);
  /** Who sees its values once it isn't protected: everybody who may change things here, as in the others. */
  const letIn = () => {
    const n = of.secrets.filter((s) => s.cells[e.slug]).length;
    const what = of.half ? "what's in it" : n ? `its ${many(n, "value")}` : "what's put in it";
    const more = people
      ?.filter((p) => !p.inactive && p.ways[0].role === "developer")
      // One with environments of their own sees those, protected or not, and no others.
      .filter(({ ways }) => ways.some((w) => w.role === "developer" && !w.environments) && !ways.some((w) => w.environments?.includes(e.slug)))
      .map((p) => p.handle);
    const who = !more || unseen.length ? `Every developer in ${project.name}` : more.length > 4 ? `${more.slice(0, 3).join(", ")} and ${more.length - 3} more` : listed(more);
    const read = who ? `${who} will see ${what}. Checks and previews can read ${n > 1 ? "them" : "it"} too.` : `Checks and previews can read ${what} then, also with code nobody approved.`;
    return e.approvals > 0 ? `${read} Changes no longer wait for approval.` : read;
  };
  const rename = async (slug: string) => {
    const from = e.slug;
    const move = async (from: string, to: string) => {
      try {
        await toDo(`Call ${e.name} ${to} in code`, () => api.updateEnvironment(from, { slug: to }));
      } catch (x) {
        if (!(x instanceof SecretsError && x.code === "confirm_required")) throw x;
        if (!(await confirmAction(`Call it ${to}? ${renaming(x.message, from)}`, { action: "Change it", danger: false }))) return false;
        await toDo(`Call ${e.name} ${to} in code`, () => api.updateEnvironment(from, { slug: to }, to));
      }
      of.changed();
      if (asked.env === from) go({ env: to }, true);
      return true;
    };
    try {
      if (await move(from, slug)) desk.kept.keep(`It's ${slug} in code now`, () => void desk.kept.save(() => move(slug, from), { say: "Undone" }));
    } catch (x) {
      noticeFailed("Couldn't change it", x);
    }
  };
  const place = (n: number) => {
    const was = of.envs.map((x) => x.slug);
    const to = was.filter((s) => s !== e.slug);
    to.splice(n, 0, e.slug);
    change<string[]>((order) => show({ environments: of.overview.value!.environments.map((x) => ({ ...x, position: order.includes(x.slug) ? order.indexOf(x.slug) : x.position })) }), api.order, to, was);
  };
  return (
    <>
      {source && (
        <Setting
          name="Nothing in it yet"
          hint="You choose what's copied."
          control={
            <button className="ls-button" onClick={() => go({ place: "compare", from: source.slug, into: e.slug, item: null })}>
              Copy from {source.name}
            </button>
          }
        />
      )}
      <Setting
        name="Protected"
        hint="Developers don't see its values, and checks and previews can't read them."
        control={<Switch checked={e.protected} onCheckedChange={(on) => void protect(on)} aria-label={`Protect ${e.name}`} />}
      />
      {e.protected && (
        <>
          <Setting
            name="A change needs"
            hint={
              e.approvals > most
                ? most
                  ? `Only ${many(most, "approval")} can be given here now.`
                  : "Nobody can approve here now. Add another admin, or turn it off."
                : e.approvals
                  ? yes?.alone && "Nobody can approve what you change. You'd have to put it in without one."
                  : !most && "Nobody approves their own, so for that there has to be another admin."
            }
            control={!most && !e.approvals ? <button className="ls-button" onClick={(x) => openTeam({ what: "people" }, x.currentTarget)}>Add somebody</button> : <Pick label={`Approvals in ${e.name}`} value={e.approvals} options={withOwn(([[0, "No approval"], [1, "1 approval"], [2, "2 approvals"], [3, "3 approvals"]] as const).filter(([n]) => n <= most), e.approvals, approvals)} onChange={(n) => policy({ approvals: n }, n ? `A change needs ${approvals(n)}` : "Changes save right away")} />}
          />
          {e.approvals > 0 && (
            <>
              <Setting name="Who can approve" control={<Who project={project.id} label="Who can approve" env={e.slug} value={e.approvers} onChange={named} />} />
              <Setting name="Who can skip it" hint={`${e.bypass?.length ? "" : "Now every admin can. "}They have to write down why.`} control={<Who project={project.id} label="Who can skip it" env={e.slug} value={e.bypass ?? []} onChange={(who) => policy({ bypass: who.length ? who : null })} />} />
              <Setting
                name="An approval counts for"
                hint="After that the change needs a new one."
                control={<Pick label="How long an approval counts" value={e.approval_ttl_days} options={withOwn([[1, "1 day"], [7, "7 days"], [14, "14 days"], [30, "30 days"]], e.approval_ttl_days, (n) => many(n, "day"))} onChange={(approval_ttl_days) => policy({ approval_ttl_days })} />}
              />
            </>
          )}
          <Setting name="Sign in again" hint="Before somebody opens or deletes a value, if they last did over two hours ago." control={<Switch checked={e.step_up} onCheckedChange={(step_up) => policy({ step_up })} aria-label="Sign in again before a value is opened" />} />
          <Setting name="Ask before opening a value" hint={most || e.reveal_approval ? "Somebody else says yes each time. Apps don't wait for it." : "Somebody else says yes each time, and there is no other admin here."} control={<Switch disabled={!most && !e.reveal_approval} checked={e.reveal_approval} onCheckedChange={(reveal_approval) => policy({ reveal_approval })} aria-label="Ask before opening a value" />} />
          {e.reveal_approval && (
            <Setting
              name="Approval for syncs and gateways lasts"
              hint="Then somebody has to renew it."
              control={<Pick label="How long that lasts" value={e.lasting_days ?? 0} options={withOwn([[0, "As long as it's there"], [30, "30 days"], [90, "90 days"], [365, "A year"]], e.lasting_days ?? 0, (n) => many(n, "day"))} onChange={(n) => policy({ lasting_days: n || null })} />}
            />
          )}
          <Setting name="Announce requests" hint="In a channel, through a webhook of Slack, Discord or your own.">
            {e.notify && (
              <Lines>
                <Line label={`Stop telling ${e.notify}`} remove={() => void confirmAction(`Stop telling ${e.notify}? roll doesn't show the address again, so to undo it you'd paste it once more.`, { action: "Stop" }).then((yes) => void (yes && desk.kept.save(() => api.policy(e.slug, { protected: true, approvals: e.approvals, approvers: e.approvers, notify_url: null }).then(of.changed), { say: `${e.notify} isn't told any more` })))}>
                  <Link2 />
                  <b data-wide>{e.notify}</b>
                  <span className="ls-gap" />
                </Line>
              </Lines>
            )}
            <AddLine hint="https://hooks.slack.com/…" check={(v) => (/^https:\/\/[^\s/]+/.test(v) ? undefined : "An address that starts with https://")} add={(notify_url) => void desk.kept.save(() => api.policy(e.slug, { protected: true, approvals: e.approvals, approvers: e.approvers, notify_url }).then(of.changed), { say: "It's told from now on" })}>
              {e.notify ? "Use another address" : "Add an address"}
            </AddLine>
          </Setting>
          <ByThemselves desk={desk} e={e} />
        </>
      )}
      <Ruled desk={desk} e={e} />
      <Setting
        name="Remind about old values"
        hint="When nobody changed one for this long. It keeps working."
        control={<Amount value={e.max_age_days} unit="days" label={`Days before a value in ${e.name} is old`} none="Never" onChange={(n) => change<number | null>((max_age_days) => showEnv(e.slug, { max_age_days }), (max_age_days) => api.updateEnvironment(e.slug, { max_age_days }), n && Math.min(3650, Math.max(1, Math.round(n))), e.max_age_days)} />}
      />
      <Setting name="Name" control={<TextField words value={e.name} name={`Name of ${e.name}`} wrong={(v) => (!v ? "It needs a name" : v.length > 48 ? "Up to 48 letters" : undefined)} save={(name) => change<string>((name) => showEnv(e.slug, { name }), (name) => api.updateEnvironment(e.slug, { name }), name, e.name)} />} />
      <Setting name="In code" hint={<>As in <code>{`\${${e.slug}.KEY}`}</code>. References to it in {project.name} are updated too.</>} control={<TextField value={e.slug} name={`What ${e.name} is called in code`} wrong={(v) => (!ENV_SLUG.test(v) ? SLUG : of.overview.value!.environments.some((x) => x !== e && x.slug === v) ? "There's one with that name" : undefined)} save={(v) => void rename(v)} />} />
      {of.envs.length > 1 && <Setting name="Order" control={<Pick label={`Where ${e.name} stands`} value={of.envs.indexOf(e)} options={of.envs.map((_, i) => [i, standing(i, of.envs.filter((x) => x !== e))] as const)} onChange={place} />} />}
      <Setting
        name="Go back"
        hint="To how it was before any change. You see what that does first."
        control={
          <button className="ls-button" onClick={() => go({ place: "activity", show: "changed", env: e.slug, item: null })}>
            Choose a change
          </button>
        }
      />
      {of.envs.length > 1 && <Delete desk={desk} e={e} />}
    </>
  );
}

/** Folders with a rule of their own. The rule outlives its folder, so this is the one place that always has it. */
function Ruled({ desk, e }: { desk: Desk; e: Environment }) {
  const { of, api, kept, base } = desk;
  const path = `${base}/environments/${encodeURIComponent(e.slug)}/folder-policies`;
  const rules = useKnown<FolderPolicy[]>(path, { read: () => read(path) });
  if (rules.value && !rules.value.length) return null;
  const stop = ({ path, approvals, approvers, approval_ttl_days }: FolderPolicy, name: string) =>
    void kept.save(() => toDo(`Stop asking for approval in ${name}`, () => api.deleteFolderPolicy(e.slug, path)).finally(rules.again), {
      say: `Nothing is set for ${name} in ${e.name} any more`,
      undo: () => toDo(`Ask for approval in ${name} again`, () => api.setFolderPolicy(e.slug, path, { approvals, approvers, approval_ttl_days })).finally(rules.again),
    });
  return (
    <Setting name="Folders that ask first" hint="A change in one needs an approval. That stays set when the folder is deleted.">
      <Lines>
        <Reading of={rules} what="which folders ask" />
        {rules.value?.map((p) => {
          const name = p.path === "/" ? "every folder" : p.path.slice(1);
          return (
            <Line key={p.path} label={`Stop asking for approval in ${name}`} remove={() => stop(p, name)}>
              <b data-wide>{p.path === "/" ? "Every folder" : name}</b>
              {p.path !== "/" && of.grids.value && !of.half && !of.folders.includes(p.path) && <span>No such folder now</span>}
              <span className="ls-gap" />
              <span>{approvals(p.approvals)}</span>
            </Line>
          );
        })}
      </Lines>
    </Setting>
  );
}

/** The ones that were deleted and can still be brought back. */
const useDeleted = (desk: Desk) => useKnown<DeletedProject[]>(`${desk.base}/deleted`, { every: 60_000, read: async () => (await deletedProjects()).filter((d) => d.project === desk.project.id && d.environment) });
const bringBack = (desk: Desk, slug: string, name: string) =>
  recoverEnvironment(desk.project.id, slug)
    .then(
      (r) => showNotice({ text: r.rotation_failed.length ? `${name} is back. ${listed(r.rotation_failed)} still ${r.rotation_failed.length === 1 ? "needs" : "need"} a new value` : `${name} is back`, error: r.rotation_failed.length > 0 }),
      (x) => noticeFailed(`Couldn't bring ${name} back`, x),
    )
    .finally(desk.of.changed);

function Deleted({ desk }: { desk: Desk }) {
  const { value = [], again } = useDeleted(desk);
  const who = useWho();
  const [busy, setBusy] = useState("");
  if (!value.length) return null;
  return (
    <Setting name="Deleted">
      <Lines>
        {value.map(({ environment: slug = "", deleted_at, deleted_by, purge_at }) => (
          <Line key={slug}>
            <code>{slug}</code>
            <span>
              {agoMs(deleted_at)}, {who(deleted_by)}
            </span>
            <span className="ls-gap" />
            <span className="ls-less">Gone for good {untilMs(purge_at)}</span>
            <button className="ls-button" disabled={!!busy} onClick={() => (setBusy(slug), void bringBack(desk, slug, slug).finally(() => (setBusy(""), void again())))}>
              {busy === slug ? "One moment…" : "Bring it back"}
            </button>
          </Line>
        ))}
      </Lines>
    </Setting>
  );
}

const usePreviews = (desk: Desk) => {
  const path = `${desk.base}/environments`;
  return useKnown<Environment[]>(desk.can.manage ? path : null, { every: 60_000, read: async () => (await read<Environment[]>(path)).filter((e) => e.kind === "ephemeral") });
};

const LOSE: readonly (readonly [EnvironmentBreak["via"][], (names: string, n: number) => string])[] = [
  [["service"], (names) => `${names} can't start again without it.`],
  [["reference", "import"], (names, n) => `${names} ${n === 1 ? "takes" : "take"} a value from it.`],
  [["sync"], (names, n) => `The ${n === 1 ? "sync" : "syncs"} to ${names} ${n === 1 ? "stops" : "stop"}.`],
  [["sandbox"], (names, n) => `${names} ${n === 1 ? "copies" : "copy"} from it.`],
  [["identity", "token"], (names, n) => `${names} ${n === 1 ? "is" : "are"} let into it.`],
];
const nameOf = (b: EnvironmentBreak) => (b.key ? `${b.key} in ${b.project ? "another project" : b.environment}` : (b.name ?? (b.path === "/" || !b.path ? b.environment : `${b.path.slice(1)} in ${b.environment}`)));

function Delete({ desk, e }: { desk: Desk; e: Environment }) {
  const { of, api, project, base } = desk;
  const path = `${base}/environments/${encodeURIComponent(e.slug)}/deletion`;
  const would = useKnown<EnvironmentDeletion>(path, { read: () => read(path) });
  const previews = usePreviews(desk);
  const its = (previews.value ?? []).filter((p) => p.base === e.slug);
  const deleted = useDeleted(desk);
  const { go } = usePageAddress();
  const w = would.value;
  if (!w)
    return (
      <Setting name={`Delete ${e.name}`}>
        <Lines>
          <Reading of={would} what="what would go with it" />
        </Lines>
      </Setting>
    );
  const lost = LOSE.flatMap(([via, say]) => {
    const names = [...new Set(w.breaks.filter((b) => via.includes(b.via)).map(nameOf))];
    return names.length ? [say(names.length > 4 ? `${names.slice(0, 3).join(", ")} and ${names.length - 3} more` : listed(names), names.length)] : [];
  });
  const names = `${listed(its.map((p) => p.slug))} ${its.length === 1 ? "is a preview" : "are previews"}`;
  // Nothing goes before somebody said yes, and the server deletes no environment that a preview reads from.
  if (w.needs_request && its.length) return <Setting name={`Delete ${e.name}`} hint={`It takes an approval, and ${names} of it. Delete ${its.length === 1 ? "that" : "those"} first, under Previews.`} />;
  const done = async () => {
    const now = its.length ? await read<EnvironmentDeletion>(path) : w;
    if (now.needs_request && its.length) {
      void would.again();
      throw new Error("Deleting it takes an approval now");
    }
    for (const p of its) await api.deleteEnvironment(p.slug);
    const gone = await toDo(`Delete ${e.name}`, () => api.deleteEnvironment(e.slug, e.slug));
    of.changed();
    void deleted.again();
    void previews.again();
    if (gone && "request" in gone) {
      showNotice({ text: `Asked to delete ${e.name}. It goes when that's approved`, action: { label: "Look", run: () => go({ place: "approvals", item: null }) } });
      return;
    }
    showNotice({ text: `Deleted ${e.name}. It's kept for ${many(w.window_days, "day")}`, action: { label: "Undo", run: () => void bringBack(desk, e.slug, e.name).finally(deleted.again) } });
  };
  return (
    <DeleteForGood
      name={e.name}
      what="environment"
      verb={w.needs_request ? "Ask to delete" : "Delete"}
      back={many(w.window_days, "day")}
      says={
        <>
          {w.secrets ? `Its ${many(w.secrets, "secret")} ${w.secrets === 1 ? "goes" : "go"} with it.` : "There's nothing in it."} {lost.join(" ")} {its.length > 0 && `${names} of it and ${its.length === 1 ? "goes" : "go"} for good.`}
        </>
      }
      done={done}
    />
  );
}

const lasts = [
  [1, "For a day"],
  [7, "For 7 days"],
  [30, "For 30 days"],
  [0, "Until it's deleted"],
] as const;
/** Environments that hold only what's different from another one, as a pull request's preview does. */
function Previews({ desk }: { desk: Desk }) {
  const { of, api, kept } = desk;
  const all = usePreviews(desk);
  const { go } = usePageAddress();
  const [adding, setAdding] = useState(false);
  const [slug, setSlug] = useState("");
  const [label, setLabel] = useState("");
  const [base, setBase] = useState(of.envs.find((e) => e.slug === "staging")?.slug ?? of.envs[0]?.slug);
  const [days, setDays] = useState<number>(1);
  const [wrong, setWrong] = useState("");
  const nameOf = (slug: string | null) => of.envs.find((e) => e.slug === slug)?.name ?? slug;
  const again = () => (void all.again(), of.changed());
  const close = () => (setAdding(false), setSlug(""), setLabel(""), setWrong(""));
  const labels = label.split(/[\s,]+/).filter(Boolean).map((l) => l.split("="));
  const add = async () => {
    if (!ENV_SLUG.test(slug)) return setWrong(SLUG);
    if (labels.some((l) => l.length !== 2 || !l.every((x) => LABEL_PART.test(x)))) return setWrong("A label is like pr=117");
    try {
      await api.createEnvironment({ slug, kind: "ephemeral", base, labels: Object.fromEntries(labels), ...(days && { ttl_minutes: days * 1440 }) });
      close();
      kept.keep(`Made ${slug}`, () => void kept.save(() => api.deleteEnvironment(slug).then(again), { say: "Undone" }));
    } catch (e) {
      setWrong(e instanceof Error ? e.message : String(e));
    }
    again();
  };
  const drop = async (text: string, run: () => Promise<unknown>, say: string) => {
    if (await confirmAction(`${text} What was set only there is gone for good.`, { action: "Delete", danger: true })) void kept.save(() => run().finally(again), { say });
  };
  return (
    <Folded title="Previews" says={all.value && (all.value.length || "None")}>
      <Setting hint="Each reads from another environment and keeps only what's different. roll makes one for every preview of your code.">
        <Lines>
          <Reading of={all} what="the previews" />
          {all.value?.map((p) => (
            <Line key={p.id} label={`Delete ${p.slug}`} remove={() => void drop(`Delete ${p.slug}?`, () => api.deleteEnvironment(p.slug), `Deleted ${p.slug}`)}>
              <button className="sk-link" title="What it has of its own" onClick={() => go({ place: null, item: null, env: p.slug })}>
                <code>{p.slug}</code>
              </button>
              <span data-wide>
                reads {nameOf(p.base)}
                {p.secrets > 0 && `, ${p.secrets} of its own`}
              </span>
              <span className="ls-gap" />
              {Object.entries(p.labels).map(([k, v]) => {
                const those = all.value!.filter((x) => x.labels[k] === v);
                return (
                  <button key={k} className="ls-button ls-less" data-quiet title={`Delete ${those.length === 1 ? "the one" : `the ${those.length}`} with ${k}=${v}`} onClick={() => void drop(`Delete ${listed(those.map((x) => x.slug))}?`, () => api.deleteByLabel(`${k}=${v}`), `Deleted ${listed(those.map((x) => x.slug))}`)}>
                    {k}={v}
                  </button>
                );
              })}
              <span>{p.expires_at ? `Ends ${untilMs(p.expires_at)}` : "Stays"}</span>
            </Line>
          ))}
        </Lines>
        {adding ? (
          <Form send={() => void add()} close={close}>
            <input autoFocus value={slug} onChange={(e) => (setSlug(e.target.value.toLowerCase()), setWrong(""))} placeholder="pr-117" aria-label="What it's called" aria-invalid={!!wrong} aria-describedby={wrong ? "sk-preview-wrong" : undefined} autoComplete="off" spellCheck={false} />
            <input value={label} onChange={(e) => (setLabel(e.target.value), setWrong(""))} placeholder="Labels, like pr=117" aria-label="Labels" autoComplete="off" spellCheck={false} />
            <Pick label="Reads from" value={base} options={of.envs.map((e) => [e.slug, `Reads ${e.name}`] as const)} onChange={setBase} />
            <Pick<number> label="How long it's there" value={days} options={lasts} onChange={setDays} />
            <button className="ls-button">Make it</button>
            <Cancel close={close} />
            {wrong && <p id="sk-preview-wrong">{wrong}</p>}
          </Form>
        ) : (
          <AddButton onClick={() => setAdding(true)}>New preview</AddButton>
        )}
      </Setting>
    </Folded>
  );
}
