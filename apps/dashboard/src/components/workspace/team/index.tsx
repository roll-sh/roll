import { Pause } from "lucide-react";
import { Suspense, useEffect, useLayoutEffect, useMemo, useRef } from "react";
import type { WorkspaceProject } from "@/lib/workspace-api";
import { Portrait } from "@/components/repo/avatar";
import { onDemand } from "../../on-demand";
import type { Marks } from "../canvas/card";
import { useProjectPeople } from "./people";
import { useMe, useMyHandle, useNews } from "./news";
import { useNames, takerOf, whoOf } from "./who";
import { shortOf, takersOf, useProblems } from "./problem";
import { keyTaken, opened } from "@/lib/opened";
import { envName } from "../../resource/service/words";
import { useHalt } from "./deploys";
import { whenOf } from "./when";
import { useAnswered, useAsksForMe, useMyId } from "./role";
import { closeTeam, haveColumn, inColumn, openTeam, useHasColumn, useTeamOpen } from "./open";
import { useTeamAddress } from "./address";
import { useHasApps } from "./runs";
import { Pop } from "./pop";
import type { First } from "./panel";
import "./team.css";

export { inColumn, openTeam, useTeamOpen } from "./open";
export { useProjectPeople } from "./people";

const PeoplePanel = onDemand(() => import("./panel").then((m) => m.default));

const HappenedPanel = onDemand(() => import("./happened").then((m) => m.default));

const ProblemPanel = onDemand(() => import("./problem-panel").then((m) => m.default));

const DeploysPanel = onDemand(() => import("./deploys-panel").then((m) => m.default));

const RolePanel = onDemand(() => import("./role-panel").then((m) => m.default));

const AskPanel = onDemand(() => import("./ask-panel").then((m) => m.default));

/** Beside the project's name: that deploys to Production are stopped, and what others changed since. */
export function ChangedSince({ project }: { project: WorkspaceProject }) {
  return (
    <>
      <Halted project={project} />
      <Changed project={project} />
    </>
  );
}

/** On a phone the header has no room for it: a line of its own under it, only while something's stopped. */
export const HaltedLine = ({ project }: { project: WorkspaceProject }) => <Halted project={project} line />;

function Halted({ project, line }: { project: WorkspaceProject; line?: boolean }) {
  const halt = useHalt(project);
  const open = useTeamOpen()?.what === "deploys";
  if (!halt) return null;
  const until = halt.until && whenOf(halt.until);
  const more = [until && `Until ${until}`, halt.why].filter(Boolean).join(". ");
  return (
    <button type="button" className={line ? "tw-haltline" : "tw-new tw-halt"} data-team="deploys" aria-haspopup="dialog" aria-expanded={open} aria-label={[halt.says, more].filter(Boolean).join(". ")} title={more || undefined} onPointerEnter={DeploysPanel.warm} onClick={(e) => (open ? closeTeam() : openTeam({ what: "deploys" }, e.currentTarget))}>
      <Pause size={14} strokeWidth={1.5} /> <span>{line && until ? `${halt.says} until ${until}` : halt.says}</span>
    </button>
  );
}

/** While others changed something this person hasn't looked at. */
function Changed({ project }: { project: WorkspaceProject }) {
  const { cards, unseen, since } = useNews(project);
  const open = useTeamOpen()?.what === "happened";
  if (!since || (!unseen && !open)) return null;
  return (
    <button type="button" className="tw-new" data-team="happened" aria-haspopup="dialog" aria-expanded={open} aria-label={`${open ? cards.length : unseen} changed since your last visit`} title="Changed since your last visit" onPointerEnter={HappenedPanel.warm} onClick={(e) => (open ? closeTeam() : openTeam({ what: "happened" }, e.currentTarget))}>
      <i /> {open ? cards.length : unseen} <span>changed</span>
    </button>
  );
}

/** In the project's header: who's in it, and everything about that behind it. Who asks for a role is counted once, by the top bar's "waiting". */
export function PeopleButton({ project }: { project: WorkspaceProject }) {
  const { people } = useProjectPeople(project);
  const open = useTeamOpen()?.what === "people";
  const asks = useAsksForMe(project.id);
  const asked = asks.length === 1 ? `${asks[0].handle} asks for a role` : asks.length ? `${asks.length} people ask for a role` : "";
  const some = (people ?? []).filter((p) => !p.inactive);
  return (
    <button
      type="button"
      className="tw-here"
      data-team="people"
      aria-haspopup="dialog"
      aria-expanded={open}
      aria-label={[some.length ? `People, ${some.length}` : "People", asked].filter(Boolean).join(". ")}
      title={asked || "People"}
      onPointerEnter={PeoplePanel.warm}
      onClick={(e) => (open ? closeTeam() : openTeam({ what: "people" }, e.currentTarget))}
    >
      {some.slice(0, 3).map((p) => (
        <Portrait key={p.user} name={p.handle} size={22} />
      ))}
      {(some.length > 3 || !some.length) && <span>{some.length > 3 ? `+${some.length - 3}` : "People"}</span>}
    </button>
  );
}

const none: never[] = [];
/** Once on the project's page, whatever tab it's at: draws what `openTeam` asks for. */
export function Team({ project, onLeft, beside = openTeam }: { project: WorkspaceProject; onLeft: () => void; /** Opens what stands beside the canvas, once whatever covers it is closed. */ beside?: typeof openTeam }) {
  const up = useTeamOpen();
  useTeamAddress();
  const column = useHasColumn();
  /** What's on top inside the panel takes Escape, or a press outside, before the panel does. */
  const first = useRef<First>(null);
  const names = useNames(project, none);
  const apps = useHasApps(project);
  const me = useMyId();
  useAnswered(project, (u) => (u === me ? "You" : names.get(u) ?? "An admin"), envName);
  if (up?.what === "people")
    return (
      <Pop key="people" from={up.from} wide={440} label={`People in ${project.name}`} close={(by) => first.current?.(by) || closeTeam()}>
        <Suspense fallback={<div className="tw-wait" aria-busy="true" />}>
          <PeoplePanel key={up.at ?? (up.draft && up.invite)} project={project} invite={up.invite} draft={up.draft} at={up.at} first={first} close={closeTeam} onLeft={onLeft} history={() => beside({ what: "happened", all: true }, up.from)} deploys={apps ? () => openTeam({ what: "deploys" }, up.from) : undefined} />
        </Suspense>
      </Pop>
    );
  if (up?.what === "deploys")
    return (
      <Pop key="deploys" from={up.from} wide={440} label="Deploys to Production" close={(by) => first.current?.(by) || closeTeam()}>
        <Suspense fallback={<div className="tw-wait" aria-busy="true" />}>
          <DeploysPanel key={String(up.stop)} project={project} stop={up.stop} first={first} close={closeTeam} />
        </Suspense>
      </Pop>
    );
  if (up?.what === "role")
    return (
      <Pop key="role" from={up.from} wide={440} label="A role for a while" close={(by) => first.current?.(by) || closeTeam()}>
        <Suspense fallback={<div className="tw-wait" aria-busy="true" />}>
          <RolePanel key={up.link} project={project} link={up.link} first={first} close={closeTeam} />
        </Suspense>
      </Pop>
    );
  if (up?.what === "ask")
    return (
      <Pop key={up.id} from={up.from} wide={440} label="A role for a while" close={(by) => first.current?.(by) || closeTeam()}>
        <Suspense fallback={<div className="tw-wait" aria-busy="true" />}>
          <AskPanel project={project} id={up.id} first={first} close={closeTeam} />
        </Suspense>
      </Pop>
    );
  if (up?.what === "happened" && !column)
    return (
      <Pop key="happened" from={up.from} wide={440} label={`What happened in ${project.name}`} close={closeTeam}>
        <Suspense fallback={<div className="tw-wait" aria-busy="true" />}>
          <HappenedPanel project={project} all={up.all} wrongs={up.wrongs} close={closeTeam} gone={closeTeam} />
        </Suspense>
      </Pop>
    );
  if (up?.what === "problem" && !column)
    return (
      <Pop key={up.alert} from={up.from} wide={400} label="What's wrong" close={closeTeam}>
        <Suspense fallback={<div className="tw-wait" aria-busy="true" />}>
          <ProblemPanel project={project} card={up.card} alert={up.alert} close={closeTeam} gone={closeTeam} />
        </Suspense>
      </Pop>
    );
  return null;
}

/**
 * What changed, or what's wrong with an app, in a column beside the canvas instead of over it. It's nothing while it's closed. Mount it
 * only where there's room for both: without it `Team` lets the list float, and on a phone it's a sheet.
 */
export function TeamColumn({ project }: { project: WorkspaceProject }) {
  const up = useTeamOpen();
  useLayoutEffect(haveColumn, []);
  const on = inColumn(up);
  useEffect(() => {
    if (!on) return;
    const press = (e: KeyboardEvent) => {
      if (e.key !== "Escape" || opened() || (keyTaken(e) && !(e.target as HTMLElement).closest?.(".tw-column"))) return;
      e.stopPropagation();
      closeTeam();
    };
    window.addEventListener("keydown", press, true);
    return () => window.removeEventListener("keydown", press, true);
  }, [on]);
  if (up?.what === "problem")
    return (
      <aside className="tw-column" aria-label="What's wrong">
        <Suspense fallback={<div className="tw-wait" aria-busy="true" />}>
          <ProblemPanel key={up.alert} project={project} card={up.card} alert={up.alert} close={closeTeam} />
        </Suspense>
      </aside>
    );
  if (up?.what !== "happened") return null;
  return (
    <aside className="tw-column" aria-label={`What happened in ${project.name}`}>
      <Suspense fallback={<div className="tw-wait" aria-busy="true" />}>
        <HappenedPanel key={String(up.all)} project={project} all={up.all} wrongs={up.wrongs} close={closeTeam} />
      </Suspense>
    </aside>
  );
}

/**
 * For the canvas: who changed a card since this person's last visit, on its corner; who's on an app's problem,
 * or the button that opens it, in its foot, and what's wrong; and which cards what's open is about.
 */
export function useTeamOnCards(project: WorkspaceProject): { marks: ReadonlyMap<string, Marks>; about?: readonly string[] } {
  const { cards, unseen } = useNews(project);
  const up = useTeamOpen();
  const listed = up?.what === "happened" && !up.all;
  const did = useMemo(() => cards.flatMap(([, all]) => all), [cards]);
  const names = useNames(project, did);
  const me = useMe();
  const mine = useMyHandle();
  const problems = useProblems(project).of;
  const asked = up?.what === "problem" ? up.card : undefined;
  return useMemo(() => {
    const keys = cards.flatMap(([card]) => (card ? [card] : []));
    const marks = new Map<string, Marks>();
    if (unseen || listed)
      for (const [card, [{ who }]] of cards) {
        const by = whoOf(who, names);
        if (card) marks.set(card, { corner: <span className="tw-mark" title={`Changed since your last visit, last by ${by.name}`}>{by.kind === "person" ? <Portrait name={by.name} size={20} /> : <i />}</span> });
      }
    for (const [card, all] of problems) {
      const [by] = takersOf(all).map((t) => takerOf(t, names, me, mine));
      const says = by ? by.name : "See it";
      const button = (
        <button
          type="button"
          className="tw-take"
          data-main={by ? undefined : ""}
          aria-label={by ? `${by.name} ${by.me ? "are" : "is"} on it. What happened` : undefined}
          title={by ? `${by.name} ${by.me ? "are" : "is"} on it` : undefined}
          onPointerEnter={ProblemPanel.warm}
          onClick={(e) => openTeam({ what: "problem", card, alert: all[0].id }, e.currentTarget)}
        >
          {by ? (
            <>
              {by.who.kind === "person" && <Portrait name={by.who.name} size={16} />} {says}
            </>
          ) : (
            says
          )}
        </button>
      );
      marks.set(card, { ...marks.get(card), wrong: shortOf(all[0]), foot: { button, says, face: by?.who.kind === "person" } });
    }
    return { marks, about: asked ? [asked] : listed ? keys : undefined };
  }, [cards, unseen, listed, names, problems, asked, me, mine]);
}
