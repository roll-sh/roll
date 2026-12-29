import { useState, type ReactNode } from "react";
import { aboutAsk, approvableTogether, says, untold, type About } from "@/lib/access-about";
import type { Approval } from "@/lib/access-api";
import { approvalsApi, askedBecause } from "@/lib/access-approvals";
import { asking, type Names, type Part } from "@/lib/access-words";
import { previewAskAt, type PreviewAsk } from "@/lib/home-waiting";
import { useSession } from "@/lib/accounts-session";
import { projectsWith } from "@/lib/desks";
import { useKnown } from "@/lib/known";
import { useOrgs, whoseProject } from "@/lib/org-scope";
import { toDo } from "@/lib/reauth";
import { callQuiet } from "@/lib/roll-api";
import { secretAsksAt, type SecretAsk } from "@/lib/secrets-waiting";
import type { Member, WorkspaceProject } from "@/lib/workspace-api";
import { useWorkspace } from "@/lib/workspace-store";
import { Link } from "../link";
import { OwnerMark } from "../workspace/owner-mark";
import { AboutIt } from "./about";
import { Parts, useNames } from "./names";
import { askAnswered, type useWaiting } from "./use-waiting";
import { askHref } from "./waiting";

type Waits = ReturnType<typeof useWaiting>;

/** The main button, at a row's size: a yes is never red, whatever it lets happen. Only the first row's is filled. */
const yes = "inline-flex min-h-6 items-center rounded-md max-sm:min-h-10 max-sm:px-3.5 bg-fg px-2 py-0.5 font-medium text-bg transition-opacity duration-150 hover:opacity-85 disabled:opacity-50 [li+li_&]:bg-transparent [li+li_&]:text-fg [li+li_&]:ring-1 [li+li_&]:ring-line-2 [li+li_&]:ring-inset";


const no = "inline-flex min-h-6 items-center rounded-md max-sm:min-h-10 max-sm:px-3.5 border border-line px-2 py-0.5 text-muted hover:border-line-2 hover:text-fg";

/** A request's sentence after its name, for the page and every list: the word that takes something away is red, and the thing's name opens it. */
export function Asks({ a, about, names, onOpen }: { a: Approval; about: About | null; names: Names; onOpen?: () => void }) {
  const says = asking(a, names);
  const [first, second, ...rest] = says;
  if (a.action !== "delete" || a.method === "ELEVATE" || first !== "wants to " || typeof second !== "string") return <Parts of={says} href={about?.href} onOpen={onOpen} />;
  const [does, ...words] = second.split(" ");
  return (
    <>
      wants to <span className="font-medium text-danger">{does}</span> <Parts of={[words.join(" "), ...rest]} href={about?.href} onOpen={onOpen} />
    </>
  );
}

/** One that's decided in its project: who wants what there, what it is and where. */
export interface Elsewhere {
  key: string;
  who: string;
  says: Part[];
  about: About;
  project: WorkspaceProject;
  href: string;
  at?: number;
}

/** What waits in projects' secrets and previews, as the rows they are everywhere. `ask`: whether somebody looks, so people's names are read. */
export function useElsewhere({ secrets, previews }: Pick<Waits, "secrets" | "previews">, look: boolean): Elsewhere[] {
  // One read for all of them: names are the same in each.
  const ids = [...new Set(secrets.map((s) => s.project.id))].sort();
  const people = useKnown<Member[]>(look && ids.length ? `members:${ids.join()}` : null, {
    read: () => Promise.all(ids.map((id) => callQuiet<Member[]>(`/v1/workspace/projects/${encodeURIComponent(id)}/members`).catch(() => []))).then((l) => l.flat()),
  }).value;
  const who = (by: string) => people?.find((m) => m.user === by)?.handle ?? (by.startsWith("usr_") ? "Somebody" : "A token");
  return [
    ...secrets.flatMap(({ project, asks }) => asks.map((a) => ofSecret(project, a, who(a.by)))),
    ...previews.flatMap(({ project, asks }) => asks.map((a) => ofPreview(project, a))),
  ];
}
const ofSecret = (project: WorkspaceProject, a: SecretAsk, who: string): Elsewhere => {
  const href = secretAsksAt(project.id, [a]);
  return { key: `${project.id}:${a.env}:${a.id}`, who, says: [`wants to ${a.does} `, { name: a.what }], about: { kind: "secrets", is: `in ${project.name}'s secrets, ${a.where}`, users: [], href }, project, href, at: a.at };
};
const ofPreview = (project: WorkspaceProject, a: PreviewAsk): Elsewhere => {
  const href = previewAskAt(project.id, a);
  const pull = a.number ? `pull request #${a.number}` : "a change";
  return a.wants === "run"
    ? { key: `${project.id}:${a.id}`, who: a.title, says: ["wants to run"], about: { kind: "repo", is: `${pull} in ${project.name}, from a fork. Nothing of it runs until somebody says yes`, users: [], href }, project, href }
    : { key: `${project.id}:${a.id}`, who: a.title, says: ["looks different from main"], about: { kind: "repo", is: `${pull} in ${project.name}. Somebody has to accept how its pages look`, users: [], href }, project, href };
};

/** The first of what waits (`most`: how many), each approved, denied or opened where it stands. */
export function WaitingRows({ requests, secrets, previews, most, open = true, close }: Pick<Waits, "requests" | "secrets" | "previews"> & { most?: number; open?: boolean; close?: () => void }) {
  const there = useElsewhere({ secrets, previews }, open);
  const shown = requests.slice(0, most);
  const known = useWorkspace();
  const names = useNames([]);
  return (
    <>
      {approvableTogether(shown.filter((a) => !untold(a, aboutAsk(a, known), names).length)).map((g) => (
        <Together key={g.grant_id} group={g} />
      ))}
      <ul className="divide-y divide-line">
        {shown.map((a) => (
          <Waiting key={a.id} a={a} close={close} />
        ))}
        {there.slice(0, most && Math.max(0, most - shown.length)).map((e) => (
          <Row key={e.key} who={e.who} says={<Parts of={e.says} />} about={e.about} of={e.project} onOpen={close}>
            <Link href={e.href} onClick={close} className={yes}>
              Open in {e.project.name}
            </Link>
          </Row>
        ))}
      </ul>
    </>
  );
}

function Row({ who, says, about, of, onOpen, children }: { who: string; says: ReactNode; about: About | null; /** The project it's in. */ of?: WorkspaceProject; onOpen?: () => void; children: ReactNode }) {
  return (
    <li className="space-y-1.5 px-3 py-2.5 text-[12px]">
      <div className="flex items-start gap-2">
        <p className="min-w-0 flex-1 text-muted [overflow-wrap:anywhere]">
          <b className="font-medium text-fg">{who}</b> {says}
        </p>
        {of && <Owned project={of} />}
      </div>
      {about && <AboutIt about={about} onOpen={onOpen} size={14} />}
      {children}
    </li>
  );
}

/** Whose project a request is in: the list has every space's. Nothing for somebody who's in no organisation. */
function Owned({ project }: { project: WorkspaceProject }) {
  const { orgs } = useOrgs();
  const session = useSession();
  const whose = orgs.length ? whoseProject(project, { orgs, scope: null }, session.status === "signed_in" ? session.user : null) : null;
  return whose && (
    <span className="flex max-w-32 shrink-0 items-center gap-1.5 text-subtle" title={`In ${project.name}`}>
      <OwnerMark whose={whose} size={14} />
      <span className="truncate">{whose.label}</span>
    </span>
  );
}

/** A token's reads and writes waiting together, approved in one go (each once). */
function Together({ group }: { group: { grant_name: string; ids: string[] } }) {
  const [busy, setBusy] = useState(false);
  const [failed, setFailed] = useState<string | null>(null);
  // Each once, past one that fails (decided meanwhile, expired): what failed is said.
  const approveAll = async () => {
    setBusy(true);
    setFailed(null);
    const errors: string[] = [];
    for (const id of group.ids) {
      try {
        await toDo(`Approve what ${group.grant_name} asks`, () => approvalsApi.approve(id));
        askAnswered(id);
      } catch (e) {
        errors.push(e instanceof Error ? e.message : String(e));
      }
    }
    if (errors.length) setFailed(`${errors.length} not approved: ${errors[0]}`);
    setBusy(false);
  };
  return (
    <div className="space-y-1 border-b border-line px-3 py-2 text-[12px]">
      <div className="flex items-center gap-2">
        <span className="min-w-0 flex-1 truncate text-muted">
          <b className="font-medium text-fg">{group.grant_name}</b>: these {group.ids.length} reads and writes below
        </span>
        <button type="button" onClick={() => void approveAll()} disabled={busy} className={`shrink-0 ${yes}`}>
          {busy ? <span className="shimmer">Approving…</span> : `Approve ${group.ids.length}`}
        </button>
      </div>
      {failed && <p className="text-danger">{failed}</p>}
    </div>
  );
}

/** One waiting request: who wants to do what, approve or deny it once. */
function Waiting({ a, close }: { a: Approval; close?: () => void }) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const known = useWorkspace();
  const names = useNames([]);
  const decide = async (approve: boolean) => {
    setBusy(true);
    setError(null);
    try {
      await (approve ? toDo(`Approve what ${a.grant_name} asks`, () => approvalsApi.approve(a.id)) : approvalsApi.deny(a.id));
      askAnswered(a.id);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
      setBusy(false);
    }
  };
  const about = aboutAsk(a, known);
  // A request that says more than this line (a body, a query, the branch it deletes) or that nobody
  // could tell apart by it is reviewed on its page first, as is one that takes a fresh passkey or code.
  const review = says(a) || a.fresh_factor_required || untold(a, about, names).length > 0;
  return (
    <Row who={a.grant_name} says={<Asks a={a} about={about} names={names} onOpen={close} />} about={about} of={projectsWith(a.resource, known.projects)[0]} onOpen={close}>
      {/* That its own rules ask is what every one of these is: only another reason is worth a line. */}
      {a.asked_because && a.asked_because.kind !== "rule" && a.method !== "ELEVATE" && <p className="text-subtle">{askedBecause(a.asked_because.kind)}</p>}
      <div className="flex items-center gap-1.5">
        {review ? (
          <Link href={askHref(a)} onClick={close} className={yes}>
            Review
          </Link>
        ) : (
          <button type="button" disabled={busy} onClick={() => void decide(true)} className={yes}>
            Approve
          </button>
        )}
        <button type="button" disabled={busy} onClick={() => void decide(false)} className={no}>
          Deny
        </button>
        {error && <span className="truncate text-danger">{error}</span>}
      </div>
    </Row>
  );
}
