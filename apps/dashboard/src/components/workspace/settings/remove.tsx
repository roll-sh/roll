import { useNavigate } from "@tanstack/react-router";
import { Check, ChevronDown } from "lucide-react";
import { useEffect, useMemo, useRef, useState } from "react";
import { appsApi } from "@/lib/apps-api";
import type { Overview } from "@/lib/secrets-api";
import { useKnown } from "@/lib/known";
import { noticeFailed, showNotice } from "@/lib/notice";
import { useProjectCan } from "@/lib/project-can";
import { isViewerAdmin, useViewer } from "@/lib/viewer";
import type { ResourceKind, WorkspaceProject } from "@/lib/workspace-api";
import { KIND_LABEL, resourceKey } from "@/lib/workspace-resources";
import { keepUp, useWorkspace } from "@/lib/workspace-store";
import { Menu, MenuItem, MenuPopup, MenuTrigger } from "../../agents/ui/menu";
import type { Address } from "../../resource/address";
import { Link } from "../../link";
import { Face } from "../../resource/face";
import { pathOf, read } from "../../resource/secrets/read";
import { DeleteForGood, Line, Lines, Refused, Setting } from "../../resource/settings";
import { refusalOf } from "../../resource/service/words";
import { bringProjectBack, projectHref, useDeletedProjects } from "../back";
import { askToMove, handOver, whyNot } from "../moving";
import { cutOff, deleteAll, deleteProject, forgetJob, homesOf, homesPath, lockedOf, thingsOf, turnedUp, useJob, type CutOff, type Home, type Job, type Thing } from "./going";
import { closeSettings, settingsHref } from "./open";
import { few, some } from "./words";

type Props = { project: WorkspaceProject; address: Address };
/** A project goes with everything that's in it, or not at all: what's left of it would run on where nobody finds it. */
export function Remove({ project, address }: Props) {
  const ws = useWorkspace();
  const { said } = useProjectCan(project);
  const viewer = useViewer();
  const admin = isViewerAdmin(viewer);
  const job = useJob(project.id);
  const buckets = project.resources.filter((r) => r.kind === "bucket").map((r) => r.ref);
  const locks = useKnown<ReadonlyMap<string, string>>(buckets.length ? `locked:${buckets.join()}` : null, { read: () => lockedOf(buckets) });
  // A server that brings projects back is one that says whose each thing is.
  const back = useDeletedProjects();
  const told = !!back.value;
  const homes = useKnown<Home[] | null>(told ? homesPath(project.id) : null, { read: () => homesOf(project.id) });
  const found = useMemo(() => thingsOf(project, { projects: ws.projects, inventory: ws.inventory, off: ws.off, unread: ws.unread, told, said, admin, locked: locks.value, homes: homes.value }), [project, ws.projects, ws.inventory, ws.off, ws.unread, told, said, admin, locks.value, homes.value]);

  const base = pathOf(project.id);
  const { value: secrets } = useKnown<Overview>(base, { read: () => read(base) });
  const { holds, window_days } = secrets?.deletion ?? {};
  // Only what the server says it does is promised. One without the route keeps a project that has Secrets, for whose it is and roll's admins.
  const old = back.value === null;
  // Apps deleted lately could still be brought back, into a project that's there. One that can't come back takes them along.
  const lost = useKnown<number>(old ? `lost-apps:${project.id}` : null, { read: () => appsApi.deletedServices(project.id).then((all) => all.length) }).value;
  const theirs = admin || (viewer.status === "signed_in" && !!viewer.user && viewer.user.id === project.owner);
  const days = back.value ? some(back.value.days, "day") : old && holds && window_days && theirs ? some(window_days, "day") : undefined;
  const half = job || ws.coming ? undefined : cutOff(project, ws.inventory);
  /** Those that only go when somebody says so. What was ticked before the page was closed still is. */
  const [ticked, tick] = useState<ReadonlySet<string>>(() => new Set([...(half?.meant ?? []), ...(job?.things.flatMap((t) => (t.stays ? [] : [t.key])) ?? [])]));
  // Nothing goes along with a project on an older server, so there it isn't asked.
  const things = useMemo(() => found.map((t) => (!t.ask ? t : old ? { ...t, ask: undefined } : ticked.has(t.key) ? { ...t, stays: undefined } : t)), [found, ticked, old]);

  const navigate = useNavigate();
  const open = (href: string) => void navigate({ href });
  const done = async () => {
    const { id, name } = project;
    if (window.location.pathname === projectHref(id)) await navigate({ href: "/dashboard" });
    const run = () => void bringProjectBack(project, open, { old }).catch((e) => noticeFailed(`Couldn't bring ${name} back`, new Error(refusalOf(e))));
    showNotice(days ? { text: `Deleted ${name}. You can bring it back for ${days}`, action: { label: "Bring it back", run } } : { text: `Deleted ${name}` });
    void back.again();
  };
  const stays = things.filter((t) => t.stays);
  const goes = things.filter((t) => !t.stays);
  const wait = !!ws.coming || (back.value === undefined && !back.error) || (told && homes.value === undefined && !homes.error);

  if (!job && told && homes.value === undefined && homes.error)
    return (
      <Setting name={`Delete ${project.name}`}>
        <Refused why="roll couldn't read just now what belongs to it" again={() => void homes.again()} />
      </Setting>
    );
  if (!job && !told && !wait && goes.length)
    return back.error ? (
      <Setting name={`Delete ${project.name}`}>
        <Refused why="roll couldn't read just now which of the things in it are only this project's" again={() => void back.again()} />
      </Setting>
    ) : (
      <Setting
        name={`Delete ${project.name}`}
        hint={`This roll can't delete a project together with what's in it yet. Delete ${few(goes.map((t) => t.name))} first, ${goes.length === 1 ? "on its own page, or take it" : "each on its own page, or take them"} off the canvas. Then delete ${project.name}.`}
        control={<ShowThem {...{ project, address }} things={goes} />}
      />
    );
  if (!job && !wait && things.every((t) => t.stays && !t.ask))
    return (
      <DeleteForGood
        name={project.name}
        what="project"
        back={days}
        says={
          <>
            {half && `Everything in it was deleted before the page was closed, ${project.name} is still here. `}Nobody can open it any more. {holds && `Its Secrets go with it: ${holds}. `}
            {!!lost && `${lost === 1 ? "1 deleted app" : `${lost} deleted apps`} can't be brought back afterwards. `}
            {stays.length > 3 ? `${few(stays.map((t) => t.name))} stay: they aren't only this project's.` : stays.map((t) => `${t.name} ${lower(t.stays!)}.`).join(" ")}
            {after(stays)}
          </>
        }
        done={async () => {
          const more = told && turnedUp(await homesOf(project.id).catch(() => undefined), things);
          if (more) {
            void homes.again();
            throw new Error(more);
          }
          await deleteProject(project, things);
          forgetJob(project.id);
          await done();
        }}
      />
    );
  const turn = (key: string) => tick((had) => new Set(had.has(key) ? [...had].filter((k) => k !== key) : [...had, key]));
  return <Everything {...{ project, address, job, half, things, turn, days, done, open, wait }} again={() => void homes.again()} />;
}

/** Closes the settings, which are over the canvas. Nothing where none of these has a card. */
function ShowThem({ project, address, things }: Props & { things: readonly Thing[] }) {
  if (!things.some((t) => project.resources.some((r) => resourceKey(r) === t.key))) return null;
  return (
    <button type="button" className="ls-button" onClick={() => closeSettings(address)}>
      Show {things.length === 1 ? "it" : "them"} on the canvas
    </button>
  );
}
/** Where to find what no canvas shows any more. */
const after = (things: readonly Thing[]) => {
  const on = things.filter((t) => t.stays && t.lone && t.size);
  return !on.length ? "" : ` ${few(on.map((t) => t.name))} ${on.length === 1 ? "is" : "are"} on Home then, under “Not in a project”.`;
};
const lower = (s: string) => s[0].toLowerCase() + s.slice(1);
/** For how long one can come back, into a project that's there: once it was deleted too, it comes first. The rest can't. */
const BACK: Partial<Record<ResourceKind, string>> = { service: "48 hours", search: "7 days" };

type All = Props & { job?: Job; half?: CutOff; things: Thing[]; /** One that can go along does, or doesn't any more. */ turn: (key: string) => void; /** For how long the project can come back, when it can. */ days?: string; done: () => Promise<void>; open: (href: string) => void; /** The server hasn't said yet what it can do. */ wait: boolean; /** Asks it once more what belongs to the project. */ again: () => void };
function Everything({ project, address, job, half, things, turn, days, done, open, wait, again }: All) {
  const { id, name } = project;
  const [asking, ask] = useState(false);
  const [typed, type] = useState("");
  const here = useRef(false);
  useEffect(() => {
    here.current = true;
    return () => void (here.current = false);
  }, []);
  const box = useRef<HTMLDivElement>(null);
  // From its first line, which says what goes: whoever has a keyboard on the screen would only see the field.
  useEffect(() => {
    if (!asking || !box.current) return;
    box.current.closest(".ls-setting")?.scrollIntoView({ block: "start" });
    const field = matchMedia("(pointer: fine)").matches && box.current.querySelector<HTMLElement>(".ls-typing input");
    (field || box.current).focus({ preventScroll: true });
  }, [asking]);
  const close = () => {
    ask(false);
    type("");
    forgetJob(id);
  };
  const go = async () => {
    if (await deleteAll(project, things)) return done();
    // Nobody is looking at why.
    if (!here.current) showNotice({ text: `${name} isn't deleted yet`, error: true, action: { label: "See why", run: () => open(settingsHref(id, "delete")) } });
  };

  const goes = things.filter((t) => !t.stays);
  const held = goes.filter((t) => t.held);
  // All of what's left was named when it started.
  const goesOn = half && goes.every((t) => half.meant.includes(t.key));

  // One that's ticked stays where it is in the list.
  const all = job?.things ?? [...held, ...goes.filter((t) => !t.held && !t.ask), ...things.filter((t) => t.ask), ...things.filter((t) => t.stays && !t.ask)];
  const left = things.some((t) => t.ask && t.stays);
  const total = all.filter((t) => !t.stays).length;
  const no = job?.no;
  const at = no?.key && all.find((t) => t.key === no.key);
  return (
    <Setting
      name={`Delete ${name}`}
      hint={`Everything that belongs only to ${name} is deleted with it.`}
      control={
        !asking &&
        !half &&
        !job && (
          <button
            type="button"
            className="ls-button"
            data-danger
            disabled={wait}
            onClick={() => {
              // A card that came in on the live feed doesn't say where it's at home.
              void keepUp();
              again();
              ask(true);
            }}
          >
            Delete project
          </button>
        )
      }
    >
      {(asking || half || job) && (
        <div
          className="ps-going"
          role="group"
          aria-label={`Delete ${name}`}
          tabIndex={-1}
          ref={box}
          onKeyDown={(e) => {
            if (e.key !== "Escape" || job?.now) return;
            e.preventDefault();
            e.stopPropagation();
            close();
          }}
        >
          {!job && (half || !held.length) && (
            <p className="ps-say">
              {half && (
                <>
                  <b>{name} is still here.</b> {half.gone} of {half.meant.length} {half.gone === 1 ? "was" : "were"} deleted before the page was closed.{" "}
                </>
              )}
              {!held.length && `${days ? `${name} can come back for ${days}, with its people and Secrets. ${goes.some((t) => BACK[t.kind]) ? "Once it's back, what can come back for less is in its settings, under “Recently deleted”. " : ""}${goes.some((t) => !BACK[t.kind]) ? "What's marked gone for good can't." : ""}` : ""}${after(things)}`}
            </p>
          )}
          <Lines>
            {all.map((t) => (
              <Going key={t.key} it={t} project={project} job={job} back={days && BACK[t.kind]} turn={() => turn(t.key)} see={() => address.open(t.key)} moved={() => box.current?.focus({ preventScroll: true })} />
            ))}
          </Lines>
          <div className="ps-foot">
            {job?.now ? (
              <p className="ps-say" role="status">
                {job.now === id ? `Deleting ${name}…` : `${job.gone.size} of ${total} deleted. It goes on while this tab is open.`}
              </p>
            ) : no ? (
              <>
                <p className="ps-say" role="alert">
                  <b>{at ? at.name : name} is still here.</b> {no.why.replace(/[.\s]*$/, ".")} {job.gone.size > 0 && `${job.gone.size} of ${total} ${job.gone.size === 1 ? "is" : "are"} deleted, the rest stays as it is.`}
                </p>
                <div className="ps-does">
                  {no.look ? (
                    <button
                      type="button"
                      className="ls-button"
                      onClick={() => {
                        forgetJob(id);
                        type("");
                        void keepUp();
                        again();
                        ask(true);
                      }}
                    >
                      Look at the list again
                    </button>
                  ) : (
                    <button type="button" className="ls-button" data-danger onClick={() => void go()}>
                      Go on
                    </button>
                  )}
                  {at && (
                    <button type="button" className="ls-button" onClick={() => address.open(at.key)}>
                      Open {at.name}
                    </button>
                  )}
                  <button type="button" className="ls-button" data-quiet onClick={close}>
                    Stop here
                  </button>
                </div>
              </>
            ) : held.length ? (
              <>
                <p className="ps-say">
                  <b>{few(held.map((t) => t.name))}</b> can't be deleted from here, so {name} stays too.
                </p>
                <div className="ps-does">
                  <ShowThem {...{ project, address }} things={held} />
                  <button type="button" className="ls-button" data-quiet onClick={close}>
                    Keep it
                  </button>
                </div>
              </>
            ) : goesOn ? (
              <div className="ps-does">
                <button type="button" className="ls-button" data-danger onClick={() => void go()}>
                  Go on
                </button>
                <button type="button" className="ls-button" data-quiet onClick={close}>
                  Stop here
                </button>
              </div>
            ) : (
              <form
                className="ls-typing"
                onSubmit={(e) => {
                  e.preventDefault();
                  if (typed === name) void go();
                }}
              >
                <input value={typed} onChange={(e) => type(e.target.value)} placeholder={`Type ${name}`} aria-label={`Type ${name} to confirm`} autoComplete="off" spellCheck={false} />
                <button className="ls-button" data-danger disabled={typed !== name}>
                  {!goes.length ? `Delete ${name}` : left ? `Delete ${name} and ${some(goes.length, "thing")}` : "Delete everything in it too"}
                </button>
                <ShowThem {...{ project, address }} things={goes} />
                <button type="button" className="ls-button" data-quiet onClick={close}>
                  Keep it
                </button>
              </form>
            )}
          </div>
        </div>
      )}
    </Setting>
  );
}

/** One of them, and how far it is. */
function Going({ it, project, job, back, turn, see, moved }: { it: Thing; project: WorkspaceProject; job?: Job; back?: string; turn: () => void; see: () => void; /** Another project has it now. */ moved: () => void }) {
  const gone = job?.gone.has(it.key);
  const now = job?.now === it.key;
  const not = job?.no?.key === it.key;
  const face = useRef<HTMLSpanElement>(null);
  // The page goes along with it, unless somebody looks somewhere else.
  useEffect(() => {
    const row = face.current?.parentElement;
    const before = row?.previousElementSibling?.getBoundingClientRect();
    if (now && row && (!before || (before.top > 0 && before.bottom < innerHeight))) row.scrollIntoView({ block: "nearest" });
  }, [now]);
  /** It's on its way to another project: which one, or why it isn't there. */
  const [to, setTo] = useState<{ name: string; no?: string; at?: { name: string; href: string } }>();
  const hand = async (p: WorkspaceProject) => {
    try {
      if (!(await askToMove(it, project, p, { home: "here", card: false }, (goes, yes) => (setTo({ name: p.name }), handOver(goes, p, yes, project))))) return setTo(undefined);
      // Whose it is now is the server's to say.
      await keepUp();
      moved();
      setTo(undefined);
    } catch (e) {
      const { why, at } = whyNot(e);
      setTo({ name: p.name, no: why, at });
    }
  };
  const why = !it.stays && !job && it.held ? (to?.no ? `It didn't move to ${to.name}. ${to.no}` : `${it.held}.`) : undefined;
  return (
    <Line>
      <span className="ps-face" data-gone={gone || undefined} ref={face}>
        <Face kind={it.kind} logo={it.logo} size={18} />
      </span>
      <span className="ps-thing" data-gone={gone || undefined}>
        <b>{it.name}</b>
        <small>{why ?? [KIND_LABEL[it.kind], it.under.length && some(it.under.length, "branch", "branches")].filter(Boolean).join(", ")}</small>
        {!job && !why && it.note && <small className="ps-note">{it.note}</small>}
      </span>
      {gone ? (
        <span className="ps-gone-now">
          <Check /> Deleted
        </span>
      ) : now ? (
        <>
          <span className="ls-dot" data-waiting /> <span>Deleting…</span>
        </>
      ) : not ? (
        <span className="ps-not">Still here</span>
      ) : to && !to.no ? (
        <>
          <span className="ls-dot" data-waiting /> <span role="status">Moving to {to.name}…</span>
        </>
      ) : !job && it.held ? (
        <span className="ps-does">
          {to?.at && (
            <Link className="ls-button" href={to.at.href}>
              Open {to.at.name}
            </Link>
          )}
          {it.homes?.length === 1 ? (
            <button type="button" className="ls-button" onClick={() => void hand(it.homes![0])}>
              Move to {it.homes[0].name}
            </button>
          ) : (
            !!it.homes?.length && (
              <Menu>
                <MenuTrigger className="ls-button">
                  Move to <ChevronDown className="size-3.5" strokeWidth={1.5} />
                </MenuTrigger>
                <MenuPopup align="end">
                  {it.homes.map((p) => (
                    <MenuItem key={p.id} onClick={() => void hand(p)}>
                      {p.name}
                    </MenuItem>
                  ))}
                </MenuPopup>
              </Menu>
            )
          )}
          {!it.unseen && (
            <button type="button" className="ls-button" onClick={see}>
              Open
            </button>
          )}
        </span>
      ) : (
        <>
          {it.size && (!it.stays || it.ask) && <span className="ps-size">{it.size}</span>}
          {it.ask && !job && (
            <label className="ps-tick">
              <input type="checkbox" checked={!it.stays} onChange={turn} aria-label={`Delete ${it.name} too`} /> Delete it too
            </label>
          )}
          <span className="ps-fate" data-stays={it.stays && ""}>
            {it.stays ?? (back ? `Can come back for ${back}` : "Gone for good")}
          </span>
        </>
      )}
    </Line>
  );
}
