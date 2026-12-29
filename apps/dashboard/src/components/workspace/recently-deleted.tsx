import { useNavigate } from "@tanstack/react-router";
import { useId, useState, type FormEvent, type ReactNode } from "react";
import { useSession } from "@/lib/accounts-session";
import { projectOn, type Desk } from "@/lib/desks";
import { useOrgs } from "@/lib/org-scope";
import { useKnown } from "@/lib/known";
import { noticeFailed, showNotice } from "@/lib/notice";
import { toDo } from "@/lib/reauth";
import { call } from "@/lib/roll-api";
import type { DeletedProject } from "@/lib/secrets-api";
import { deletedProjects, recoverEnvironment } from "@/lib/secrets-home";
import type { ServerlessDb } from "@/lib/serverless-api";
import type { ServerlessKind } from "@/lib/serverless-databases";
import type { DeletedWorkspaceProject } from "@/lib/workspace-api";
import { KIND_LABEL } from "@/lib/workspace-resources";
import { loadWorkspace, useWorkspace } from "@/lib/workspace-store";
import { openHref } from "../resource/address";
import { Face } from "../resource/face";
import { envName, refusalOf } from "../resource/service/words";
import { Link } from "../link";
import { bringProjectBack, useDeletedProjects } from "./back";
import { ProjectIcon } from "./project-icon";
import { few, fewOf, near, some } from "./settings/words";

const EVERY = { every: 60_000 };
/** Projects that were deleted, and environments and serverless databases of the ones that weren't, for as long as they can come back. Nothing when there are none. */
export function RecentlyDeleted({ desk }: { desk: Desk }) {
  const orgs = useOrgs();
  const { projects } = useWorkspace();
  const navigate = useNavigate();
  const who = useWho();
  const gone = useDeletedProjects();
  const secrets = useKnown<DeletedProject[]>("/v1/secrets/deleted", { ...EVERY, read: deletedProjects });
  const mine = (gone.value?.projects ?? []).filter((p) => projectOn(desk, p, orgs));
  // A server that doesn't know the route says it here, for the projects that had Secrets, and not whose they were.
  const old = gone.value === null && desk.all.includes("personal") ? (secrets.value ?? []).filter((p) => !p.environment) : [];
  const theirs = (secrets.value ?? []).flatMap((e) => {
    const project = e.environment && projects.find((p) => p.id === e.project);
    return project && projectOn(desk, project, orgs) ? [{ ...e, environment: e.environment!, of: project }] : [];
  });
  const databases = [...useDeletedDatabases("sqlite", desk), ...useDeletedDatabases("mysql", desk)];
  const [every, showEvery] = useState(false);
  if (!mine.length && !old.length && !theirs.length && !databases.length) return null;
  return (
    <section className="arrive mt-10" id="deleted">
      <h2 className="text-[17px] font-semibold tracking-[-0.03em]">Recently deleted</h2>
      <ul className="mt-3 divide-y divide-line rounded-xl border border-line-2 bg-sheet">
        {mine.map((p) => (
          <DeletedRow key={p.id} it={p} again={gone.again} />
        ))}
        {old.map((p) => (
          <Row
            key={p.project}
            face={<ProjectIcon project={{ id: p.project, name: p.name, icon: null }} className="size-7 text-[11px]" />}
            name={p.name}
            says={`Deleted ${who(p.deleted_by)}${near(p.deleted_at)}. Gone for good ${near(p.purge_at)}.`}
            more="Comes back with its people, its Secrets and the cards that were still on its canvas. Databases that were deleted don't. An app that was deleted can be brought back after that, for 48 hours."
            back={async () => {
              await bringProjectBack({ id: p.project, name: p.name }, (href) => void navigate({ href }), { old: true });
              await secrets.again();
            }}
          />
        ))}
        {theirs.map((e) => (
          <Row
            key={`${e.project}/${e.environment}`}
            face={<ProjectIcon project={e.of} className="size-7 text-[11px]" />}
            name={`${envName(e.environment)} in ${e.of.name}`}
            says={`Deleted ${near(e.deleted_at)}. Gone for good ${near(e.purge_at)}.`}
            back={async () => {
              const { rotation_failed: left } = await toDo(`Bring back ${envName(e.environment)}`, () => recoverEnvironment(e.project, e.environment));
              await secrets.again();
              showNotice({ text: left.length ? `${envName(e.environment)} is back. ${few(left)} still ${left.length === 1 ? "needs" : "need"} a new value` : `${envName(e.environment)} is back`, error: left.length > 0 });
            }}
          />
        ))}
        {databases.slice(0, every ? undefined : FIRST).map(({ kind, db, of, again }) => (
          <Row
            key={db.id}
            face={
              <span className="grid size-7 shrink-0 place-items-center">
                <Face kind={kind} size={18} />
              </span>
            }
            name={of ? `${db.name} in ${of}` : db.name}
            says={`${KIND_LABEL[kind]} database, deleted ${near(db.deleted_ms!)}.${db.purge_ms ? ` Gone for good ${near(db.purge_ms)}.` : ""}`}
            back={async () => {
              await toDo(`Bring back ${db.name}`, () => call("POST", `/v1/${kind}/databases/${encodeURIComponent(db.id)}/undelete`));
              await Promise.all([again(), loadWorkspace()]);
              showNotice({ text: `${db.name} is back`, action: { label: "Open it", run: () => void navigate({ href: openHref(`${kind}:${db.id}`) }) } });
            }}
          />
        ))}
        {!every && databases.length > FIRST && (
          <li className="px-5 py-3">
            <button type="button" onClick={() => showEvery(true)} className={BUTTON}>
              {databases.length - FIRST} more
            </button>
          </li>
        )}
      </ul>
    </section>
  );
}

/** Somebody who has a database for each customer may have deleted many. */
const FIRST = 5;
/** The deleted ones of one product. A card stays on its canvas, so its project is known; the ones of no project are the person's own. */
function useDeletedDatabases(kind: ServerlessKind, desk: Desk) {
  const orgs = useOrgs();
  const { projects, kinds } = useWorkspace();
  const { value, again } = useKnown<ServerlessDb[]>(kinds.has(kind) ? `/v1/${kind}/databases?limit=200&deleted=true` : null, EVERY);
  return (value ?? []).flatMap((db) => {
    const of = projects.find((p) => p.resources.some((r) => r.kind === kind && r.ref === db.id));
    return (of ? projectOn(desk, of, orgs) : desk.all.includes("personal")) ? [{ kind, db, of: of?.name, again }] : [];
  });
}

/** "by iris ", or nothing where nobody can say. */
function useWho() {
  const session = useSession();
  return (by: string, name?: string) => {
    const who = session.status === "signed_in" && session.user.id === by ? "you" : (name ?? (by === "operator" ? "an admin of roll" : undefined));
    return who ? `by ${who} ` : "";
  };
}

/** One that this person may bring back, and what comes back with it. */
export function DeletedRow({ it, again }: { it: DeletedWorkspaceProject; again: () => Promise<void> }) {
  const navigate = useNavigate();
  const who = useWho();
  const [taken, setTaken] = useState(false);
  const back = async (as?: string) => {
    try {
      await bringProjectBack(it, (href) => void navigate({ href }), { as });
    } catch (e) {
      // Its name went to another one meanwhile.
      if (e instanceof Error && "code" in e && e.code === "name_taken" && !as) return setTaken(true);
      throw e;
    }
    await again();
  };
  const comes = [it.members > 0 && `its ${it.members === 1 ? "one person" : some(it.members, "person", "people")}`, it.holds && `its Secrets (${it.holds})`, it.cards ? `${some(it.cards, "card")} on its canvas` : "an empty canvas"].filter((x) => typeof x === "string");
  return (
    <Row
      face={<ProjectIcon project={it} className="size-7 text-[11px]" />}
      name={it.name}
      says={`Deleted ${who(it.deleted_by, it.deleted_by_name)}${near(it.deleted_at)}. Gone for good ${near(it.until)}.`}
      more={
        <>
          Comes back with {few(comes)}. <Opens tokens={it.tokens} />
        </>
      }
      back={taken ? undefined : () => back()}
    >
      {taken && <Rename it={it} back={back} close={() => setTaken(false)} />}
    </Row>
  );
}

/** They weren't ended with the project, so whoever brings it back hears of them first. */
function Opens({ tokens }: { tokens: DeletedWorkspaceProject["tokens"] }) {
  if (!tokens) return "Access tokens that name it open it again.";
  if (!tokens.count) return null;
  const mine: { id?: string; name: string }[] = tokens.named.slice(0, 3);
  const rest = tokens.count - mine.length;
  const says = `${some(tokens.count, "access token")} ${tokens.count === 1 ? "opens" : "open"} it again`;
  if (!mine.length) return `${says}, ${rest === 1 ? "not one of yours" : "none of them yours"}.`;
  return (
    <>
      {says}:{" "}
      {fewOf(rest ? [...mine, { name: `${rest} more` }] : mine, 4).map((t, i) =>
        typeof t !== "string" && t.id ? (
          <Link key={t.id} href={`/dashboard/access/tokens/${encodeURIComponent(t.id)}`} className="break-words text-fg hover:underline">
            {t.name}
          </Link>
        ) : (
          <span key={i}>{typeof t === "string" ? t : t.name}</span>
        ),
      )}
      .
    </>
  );
}

const BUTTON = "h-8 shrink-0 rounded-lg border border-line-2 px-3 text-[13px] text-fg transition-colors hover:bg-fg/[0.04] disabled:opacity-40 pointer-coarse:h-10";
type RowProps = { face: ReactNode; name: string; says: string; more?: ReactNode; back?: () => Promise<void>; children?: ReactNode };
function Row({ face, name, says, more, back, children }: RowProps) {
  const [busy, set] = useState(false);
  const run = async () => {
    set(true);
    await back!().catch((e) => noticeFailed(`Couldn't bring ${name} back`, new Error(refusalOf(e))));
    set(false);
  };
  return (
    <li className="flex flex-wrap items-start gap-x-3 gap-y-2 px-5 py-3 text-[13px] sm:items-center">
      {face}
      <div className="min-w-0 flex-1 basis-60">
        <p className="break-words font-medium text-fg">{name}</p>
        <p className="text-pretty text-muted">
          {says} {more}
        </p>
      </div>
      {back && (
        <button type="button" disabled={busy} onClick={() => void run()} className={`${BUTTON} max-sm:ml-10`}>
          {busy ? "One moment…" : "Bring it back"}
        </button>
      )}
      {children}
    </li>
  );
}

function Rename({ it, back, close }: { it: DeletedWorkspaceProject; back: (as: string) => Promise<void>; close: () => void }) {
  const [busy, set] = useState(false);
  const [wrong, say] = useState<string>();
  const why = useId();
  const send = async (e: FormEvent<HTMLFormElement>) => {
    e.preventDefault();
    const as = String(new FormData(e.currentTarget).get("name") ?? "").trim();
    if (!as || busy) return;
    set(true);
    await back(as).then(close, (e) => say(refusalOf(e)));
    set(false);
  };
  return (
    <form onSubmit={(e) => void send(e)} onChange={() => say(undefined)} className="flex basis-full flex-wrap items-center gap-2 pl-10">
      <input name="name" autoFocus defaultValue={`${it.name}-2`} aria-label="A new name" aria-invalid={!!wrong} aria-describedby={why} autoComplete="off" spellCheck={false} className="h-8 min-w-0 flex-1 basis-44 rounded-lg border border-line-2 bg-transparent px-2.5 text-fg outline-none focus:border-accent pointer-coarse:h-10 pointer-coarse:text-[16px]" />
      <button disabled={busy} className={BUTTON}>
        {busy ? "One moment…" : "Bring it back"}
      </button>
      <button type="button" onClick={close} className="h-8 px-2 text-muted hover:text-fg pointer-coarse:h-10">
        Cancel
      </button>
      <p id={why} role={wrong ? "alert" : undefined} className={`basis-full ${wrong ? "text-danger" : "text-muted"}`}>
        {wrong ?? `Another project is called ${it.name} now, so this one needs a new name.`}
      </p>
    </form>
  );
}
