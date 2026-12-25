import { useEffect, useState, type FormEvent, type RefObject } from "react";
import { ChevronRight } from "lucide-react";
import { askAnswered } from "@/components/access/waiting";
import { Portrait } from "@/components/repo/avatar";
import { approvalsApi } from "@/lib/access-approvals";
import { useSession } from "@/lib/accounts-session";
import { useKnown } from "@/lib/known";
import { noticeOver, showNotice } from "@/lib/notice";
import { toDo } from "@/lib/reauth";
import { ApiError, callQuiet } from "@/lib/roll-api";
import type { WorkspaceProject } from "@/lib/workspace-api";
import { approvalsNeeded } from "@/lib/workspace-elevation";
import { manages } from "@/lib/workspace-members";
import { envName } from "../../resource/service/words";
import { openTeam } from "./open";
import type { First } from "./panel";
import { At, Share, Shut, useCards } from "./parts";
import { useProjectPeople } from "./people";
import { again, answerers, askPath, endOf, gives, lent, LONG, roleIn, useAsks, useMyId, whyNot, without, wrongWith, type Ask } from "./role";
import { KeysMade } from "./role-keys";
import { useOn, useRuns } from "./runs";
import { whenOf } from "./when";
import { useNames } from "./who";
import { list } from "./words";

const none: never[] = [];

/** One person's wish for a role for a while: answering it, taking it back, ending it. */
export default function AskPanel({ project, id, first, close }: { project: WorkspaceProject; id: string; first: RefObject<First | null>; close: () => void }) {
  const one = useKnown<Ask>(askPath(id), { every: 15_000, read: () => callQuiet(askPath(id)) });
  const asks = useAsks(project.id);
  const session = useSession();
  const user = session.status === "signed_in" ? session.user : undefined;
  const me = useMyId();
  const { people, groups } = useProjectPeople(project);
  const names = useNames(project, none);
  const [doing, setDoing] = useState<"yes" | "no" | "end">();
  const [why, setWhy] = useState<string>();
  /** Said only while it still stands as it did: somebody who was quicker is no mistake. */
  const [wrong, setWrong] = useState<{ says: string; at: Ask["state"] }>();
  // What was borrowed ends by itself, and this may be open then.
  const [now, setNow] = useState(Date.now);
  useEffect(() => {
    const tick = setInterval(() => setNow(Date.now()), 10_000);
    return () => clearInterval(tick);
  }, []);
  useEffect(() => {
    first.current = (by) => by === "escape" && why !== undefined && (setWhy(undefined), setWrong(undefined), true);
    return () => void (first.current = null);
  }, [first, why]);
  const card = useCards(project);
  const apps = useRuns() !== false;
  const cards = useOn(project).map((r) => ({ kind: r.kind, name: card(`${r.kind}:${r.ref}`).name }));

  const a = one.value;
  if (!a) {
    const gone = one.error instanceof ApiError && [403, 404].includes(one.error.status);
    return (
      <>
        <h2 className="tw-head">
          A role for a while <Shut close={close} />
        </h2>
        {!one.error ? (
          <div className="tw-wait" aria-busy="true" aria-label="Loading">
            <i />
            <i />
          </div>
        ) : (
          <div className="tw-say">
            <p>{gone ? "This isn't there any more, or it isn't yours to answer." : "Couldn't read who asked."}</p>
            {!gone && (
              <button type="button" className="tw-small" onClick={() => void one.again()}>
                Try again
              </button>
            )}
          </div>
        )}
      </>
    );
  }

  const said = (u: string) => (u === me ? "You" : u === a.user ? a.handle : names.get(u) ?? (u === "operator" ? "An admin" : u.startsWith("usr_") ? "Somebody" : u));
  const mine = a.user === me;
  const what = roleIn(a, envName);
  const has = lent(a, now);
  const waits = a.state === "pending" || a.state === "unconfirmed";
  const left = approvalsNeeded(a);
  const approvers = [...new Set(a.gates.flatMap((g) => g.approvers ?? []))];
  const can = answerers(approvers, people ?? none, groups, a.user);
  const answered = !!me && a.approved_by.includes(me);
  const mayAnswer = a.state === "pending" && !!user && !mine && !answered && (user.admin || can.people.some((p) => p.user === me));
  const mayEnd = mine || manages(project.role);
  const others = [...can.people.filter((p) => p.user !== me && !a.approved_by.includes(p.user)).map((p) => p.handle), ...can.others];
  const inHere = people?.find((p) => p.user === a.user);

  /** Whatever it did, what stands here is what rolld says after. */
  const act = async (at: "yes" | "no" | "end", run: () => Promise<unknown>) => {
    setWrong(undefined);
    setDoing(at);
    try {
      await run();
      askAnswered(a.id);
      setWhy(undefined);
    } catch (e) {
      setWrong({ says: wrongWith(e), at: a.state });
    } finally {
      await Promise.all([one.again(), asks.again()]);
      setNow(Date.now());
      setDoing(undefined);
    }
  };
  const end = () => approvalsApi.endElevation(a.id);
  /** What was said when it began isn't so any more. */
  const over = () => end().then(noticeOver);
  const yes = async () => {
    let enough = false;
    await act("yes", async () => {
      enough = (await toDo(`Let ${a.handle} be ${what} for ${LONG[a.for]}`, () => approvalsApi.approve(a.id))).state === "approved";
    });
    if (enough)
      showNotice({
        text: `${a.handle} is ${what} for ${LONG[a.for]}`,
        action: { label: "End it", run: () => void end().then(() => Promise.all([one.again(), asks.again()]), (e) => showNotice({ text: wrongWith(e), error: true })) },
      });
  };
  const no = (e: FormEvent) => {
    e.preventDefault();
    void act("no", () => approvalsApi.deny(a.id, why?.trim() || undefined));
  };
  const saidYes = a.approved_by.length > 0 && a.state !== "denied" && (
    <>
      <dt>Yes from</dt>
      <dd>
        {list(a.approved_by.map(said))}
        {a.granted_at && (
          <>
            {" "}
            <At ms={a.granted_at} />
          </>
        )}
      </dd>
    </>
  );

  return (
    <>
      <h2 className="tw-head">
        A role for a while
        <Share project={project.id} open={{ what: "ask", id: a.id }} />
        <Shut close={close} />
      </h2>
      <div className="tw-ask" role="status">
        <Portrait name={a.handle} size={28} />
        <div>
          <strong>{has ? `${mine ? "You're" : `${a.handle} is`} ${what} until ${whenOf(a.until!)}` : a.state === "unconfirmed" ? `${a.via ?? "A token"} asks for you to be ${what}` : `${mine ? "You asked" : a.state === "pending" ? `${a.handle} asks` : `${a.handle} asked`} to be ${what}`}</strong>
          <p>{a.reason}</p>
        </div>
      </div>
      <dl className="tw-doors">
        {!has && !waits && (
          <>
            <dt>Now</dt>
            <dd>
              <p>{endOf(a.state === "active" ? { ...a, state: "expired" } : a, said)}</p>
              {whyNot(a) && <small>{whyNot(a)}</small>}
            </dd>
          </>
        )}
        {waits && (
          <>
            <dt>For</dt>
            <dd>{LONG[a.for]} from the {left > 1 || (a.gates[0]?.approvals ?? 1) > 1 ? "last yes" : "yes"}</dd>
          </>
        )}
        {(waits || has) && (
          <>
            <dt>Gives</dt>
            <dd>{gives(a.role, a.environment ?? undefined, envName, apps)}</dd>
            <dt>Not in it</dt>
            <dd>{without(a.role, a.environment ?? undefined, cards)}</dd>
          </>
        )}
        {a.via && a.state !== "unconfirmed" && (
          <>
            <dt>Asked by</dt>
            <dd>{mine ? "your" : `${a.handle}'s`} token {a.via}, confirmed by {mine ? "you" : a.handle}</dd>
          </>
        )}
        {saidYes}
        {a.state === "pending" && (
          <>
            <dt>Needs</dt>
            <dd>
              {left} {a.approved_by.length ? "more " : ""}
              {left === 1 ? "yes" : "yeses"}
              {others.length > 0 && !mayAnswer && `, from ${others.length === left ? list(others) : `${left === 1 ? "one" : left} of ${list(others)}`}`}
              {!others.length && !mayAnswer && people && ", and nobody here can give it"}
              {mine && others.length > 0 && <small>You can close this. You&apos;re told here when they answer.</small>}
            </dd>
          </>
        )}
      </dl>
      {a.granted_at && manages(project.role) && <KeysMade project={project} ask={a} who={said(a.user)} />}
      {wrong?.at === a.state && (
        <p role="alert" className="tw-wrong tw-low">
          {wrong.says}
        </p>
      )}
      {mayAnswer &&
        (why === undefined ? (
          <footer className="tw-answer">
            <button type="button" className="tw-main tw-second" disabled={!!doing} onClick={() => (setWhy(""), setWrong(undefined))}>
              No
            </button>
            <button type="button" className="tw-main" disabled={!!doing} onClick={() => void yes()}>
              {doing === "yes" ? "One moment…" : "Yes"}
            </button>
          </footer>
        ) : (
          <form className="tw-answer" onSubmit={no}>
            <input autoFocus value={why} onChange={(e) => setWhy(e.target.value)} maxLength={300} placeholder={`Why not, for ${a.handle}`} aria-label="Why not" autoComplete="off" />
            <button type="button" className="tw-main tw-second" onClick={() => (setWhy(undefined), setWrong(undefined))}>
              Back
            </button>
            <button className="tw-main" disabled={!!doing}>
              {doing === "no" ? "One moment…" : "Say no"}
            </button>
          </form>
        ))}
      {a.state === "unconfirmed" && mine && (
        <footer className="tw-answer">
          <button type="button" className="tw-main tw-second" disabled={!!doing} onClick={() => void act("end", end)}>
            Take it back
          </button>
          <button type="button" className="tw-main" disabled={!!doing} onClick={() => void act("yes", () => approvalsApi.confirmElevation(a.id))}>
            It was me, ask
          </button>
        </footer>
      )}
      {a.state === "pending" && mine && (
        <footer className="tw-answer">
          <button type="button" className="tw-main tw-second" disabled={!!doing} onClick={() => void act("end", end)}>
            Take it back
          </button>
        </footer>
      )}
      {has && mayEnd && (
        <footer className="tw-answer">
          <button type="button" className="tw-main tw-second" disabled={!!doing} onClick={() => void act("end", over)}>
            {doing === "end" ? "Ending…" : mine ? "I'm done" : "End it now"}
          </button>
        </footer>
      )}
      {mine && !has && !waits && (
        <button type="button" className="tw-foot" onClick={() => openTeam({ what: "role", link: again(a) })}>
          Ask again <ChevronRight size={14} strokeWidth={1.5} />
        </button>
      )}
      {!mine && inHere?.direct && manages(project.role) && (waits || has) && (
        <button type="button" className="tw-foot" onClick={() => openTeam({ what: "people", at: a.user })}>
          Change {a.handle}&apos;s role <ChevronRight size={14} strokeWidth={1.5} />
        </button>
      )}
    </>
  );
}
