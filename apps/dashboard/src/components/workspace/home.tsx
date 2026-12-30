import { Suspense, useEffect, useMemo, useState } from "react";
import { useLocation } from "@tanstack/react-router";
import { Link } from "@/components/link";
import { showAgents } from "@/lib/agents-surface";
import { type Attention, changePills, firstOf, headline, KIND_ORDER, nextSteps, urgentFirst } from "@/lib/home-overview";
import { approvalPills, invitePills, NOTHING, pills, reviewPills, useInviteAsks, useNeedsSaid, useNeedsYou, useReviews } from "@/lib/home-waiting";
import { type Answer, answerOf } from "@/lib/known";
import type { ProjectFindings } from "@roll/secrets/types";
import { toFix } from "@/lib/secrets-health";
import { loadWorkspace, useWorkspace } from "@/lib/workspace-store";
import { useInPlace, useLinesPlace } from "@/lib/kept-place";
import { onDesk, projectsWith, useDesk } from "@/lib/desks";
import { useAgentsOwner, useHere } from "@/lib/on-space";
import { useOrgs } from "@/lib/org-scope";
import { productName } from "@/lib/access-approvals";
import { KIND_PRODUCT } from "@/lib/workspace-resources";
import { useContextBilling } from "@/lib/billing-summary";
import { problemPills, useProblems } from "@/lib/problems";
import { useWaiting } from "../access/use-waiting";
import { askHref } from "../access/waiting";
import { AppShell } from "../app-shell";
import { Showing } from "../desks/showing";
import { onDemand } from "../on-demand";
import { cardHref } from "../resource/address";
import { fixPills, useFindings, useToFix } from "./to-fix";
import { LoadFailed } from "../loading";
import { threadsOf, useAgentsSaid } from "./agents";
import { HomeActions, HomeCrumb } from "./home-bar";
import { HomeWhose } from "./home-whose";
import { Later, NextSteps, NOTES, NotesPlace, NumbersComing, StepsLine } from "./home-parts";
import { openNewProject } from "./new-project-open";
import { resetAt } from "@/lib/secrets-issues";
import { MODELS, useBotDays, useNumbers } from "@/lib/home-numbers";
import { billable, useMoney } from "@/lib/home-money";
import { useRoster } from "@/lib/bots-roster";
import { useProjectList } from "@/lib/project-list";
import { useViewer } from "@/lib/viewer";
import { peekReturn } from "@/lib/return-to";

// They show only once their data is here, so their code isn't in the page's first load.
const NumbersPanel = onDemand(() => import("./home-numbers").then((m) => m.NumbersPanel));
const ModelsPanel = onDemand(() => import("./home-numbers").then((m) => m.ModelsPanel));
const ProjectsPanel = onDemand(() => import("./home-panels").then((m) => m.ProjectsPanel));
const FleetPanel = onDemand(() => import("./home-panels").then((m) => m.FleetPanel));
const LoosePanel = onDemand(() => import("./home-panels").then((m) => m.LoosePanel));
const MonthPanel = onDemand(() => import("./home-panels").then((m) => m.MonthPanel));
const BotsPanel = onDemand(() => import("./home-numbers").then((m) => m.BotsPanel));
const SecretsToFix = onDemand(() => import("./secrets-to-fix").then((m) => m.SecretsToFix));
const GetApp = onDemand(() => import("./get-app").then((m) => m.GetApp));
const HomeCi = onDemand(() => import("../ci/home-ci").then((m) => m.HomeCi));
const HomeCiSetup = onDemand(() => import("../ci/home-ci-setup").then((m) => m.HomeCiSetup));
const RecentlyDeleted = onDemand(() => import("./recently-deleted").then((m) => m.RecentlyDeleted));

/** A request in one line. Its words come once something waits, not with every Home. */
function useAskLine(waits: boolean) {
  const [line, setLine] = useState<typeof import("@/lib/access-about").askLine>();
  useEffect(() => {
    if (waits && !line) void import("@/lib/access-about").then((m) => setLine(() => m.askLine), () => {});
  }, [waits, line]);
  return line;
}

/**
 * `/dashboard`: what wants the viewer, then how things are going: what was spent and what the agents
 * did a day at a time, beside the month's plan and the models, then each bot's days, what each project runs and
 * costs, and the resources by product, of what's on the desk (docs/desks.md). It's to read: bots, projects and agents are opened in the sidebar. A panel with
 * nothing in it isn't there. The page lays itself out by its own width, which a bot's panel beside
 * it narrows.
 */
export const Home = () => (
  <Showing page="home">
    <Overview />
  </Showing>
);

function Overview() {
  // Signed in through GitHub, Google or SSO from an OAuth client's or a device's page, whose long
  // address the provider's return couldn't carry: back to it, which takes the address as it opens.
  useEffect(() => {
    const to = peekReturn();
    if (to) window.location.replace(to);
  }, []);
  const ws = useWorkspace();
  const orgs = useOrgs();
  // The desk's own (lib/desks.ts): nothing here is about what isn't on it.
  const desk = useDesk();
  const personal = desk.all.includes("personal");
  const context = useMemo(() => onDesk(desk, ws.projects, ws.inventory, { orgs: orgs.orgs, status: orgs.status }), [desk, ws.projects, ws.inventory, orgs.orgs, orgs.status]);
  const listed = useProjectList().projects;
  const projects = listed.map((r) => r.project);
  const { inventory } = context;
  // What was spent on the desk's projects, and on no project by who's on it.
  const spending = useMemo(() => {
    const known = new Set(ws.projects.map((p) => p.id));
    const here = new Set(context.projects.map((p) => p.id));
    const mine = (account: string) => (account.startsWith("org_") ? (desk.all as string[]).includes(account) : personal);
    return { ...ws, inventory, days: ws.days && { ...ws.days, rows: ws.days.rows.filter((r) => (r.project && known.has(r.project) ? here.has(r.project) : mine(r.account))) } };
  }, [ws, context, inventory, desk, personal]);
  const billing = useContextBilling();
  const { data: agents, said: agentsSaid } = useAgentsSaid();
  const viewer = useViewer();
  const me = viewer.status === "signed_in" ? viewer.handle : null;
  // Everyone all of whose agents count here: the viewer and the orgs the desk holds everything of.
  const owners = orgs.status === "loading" ? [] : [...(me && personal ? [me] : []), ...orgs.orgs.filter((o) => (desk.all as string[]).includes(o.id)).map((o) => o.name)];
  const asked = useNumbers(owners, me);
  // Single projects and bots only: whose they are has more agents than theirs.
  const numbers = !owners.length && orgs.status !== "loading" && me ? { ...asked, value: null } : asked;
  /** An open daemon has no one whose agents ran. */
  const nobody = !owners.length && orgs.status !== "loading" && viewer.status !== "checking";
  const models = numbers.value ? numbers.value.models : numbers.error ? null : numbers.value === null || nobody ? [] : undefined;
  const money = useMoney({ ws: spending, projects, scope: desk.all.length === 1 && !desk.projects.length ? desk.all[0] : "personal", account: viewer.status === "signed_in" ? (viewer.user?.id ?? null) : null, orgs: orgs.orgs, owners, me, billing });
  const roster = useRoster();
  const bots = useBotDays(roster.bots, roster.read, desk.id);
  const known = ws.status === "ready";
  /** The products in these projects that haven't answered yet, and those that couldn't be read: nothing here speaks for them. */
  const silent = (late: boolean) => (known ? [...new Set(KIND_ORDER.flatMap((k) => (ws.unread?.has(k) && !!ws.coming?.has(k) === late && projects.some((p) => p.resources.some((r) => r.kind === k)) ? [productName(KIND_PRODUCT[k])] : [])))] : []);
  const [late, lost] = [silent(true), silent(false)];
  const here = useHere();
  const { owner: agentsOf } = useAgentsOwner();
  const needs = useNeedsYou();
  const told = useNeedsSaid();
  const reviews = useReviews();
  const problems = useProblems();
  const { invites, said: invitesSaid } = useInviteAsks();
  // The same ones the top bar's button counts, but those about a project that's only on another desk (its mark has a dot).
  const { requests, said: asksSaid } = useWaiting();
  const asks = requests.filter((a) => {
    const about = projectsWith(a.resource, ws.projects);
    return !about.length || about.some((p) => context.shows(p.id));
  });
  const line = useAskLine(asks.length > 0);
  const found = useFindings(0);
  const secrets = secretsToFix(found.value ?? [], context.shows);
  // The same ones a project's header and its row in the sidebar count.
  const fixes = useToFix();
  const threads = agents ? threadsOf(agents) : [];
  const waiting = threads.filter((t) => t.status === "waiting").length;
  // What's broken, then what waits for a yes, then the rest, and what's broken where they only look after all of it: a stable sort keeps each project's order.
  const wants = useInPlace(
    desk.id,
    !known
      ? []
      : [
          ...(waiting ? [{ key: AGENTS, tone: "accent" as const, text: `${waiting} ${waiting === 1 ? "agent is" : "agents are"} waiting for you`, href: "/dashboard/agents", n: waiting }] : []),
          ...projects.flatMap((p) => fixPills(p, fixes(p.id)).map((w) => ({ ...w, watched: p.role === "viewer" }))),
          ...problemPills(problems.value ?? [], (a) => (a.startsWith("org_") ? (desk.all as string[]).includes(a) : personal), desk.all.length === 1),
          ...leakedPills(secrets),
          ...changePills(projects, inventory),
          ...approvalPills(asks.map((a) => ({ id: a.id, text: line?.(a, ws) ?? `${a.grant_name} needs your approval`, href: askHref(a) }))),
          ...projects.flatMap((p) => pills(p, needs.get(p.id) ?? NOTHING)),
          ...reviewPills((reviews.value ?? []).filter((a) => here.repo(a.repo))),
          ...invitePills(invites),
        ].sort(urgentFirst),
  );
  const [first, rest] = firstOf(wants);
  const [open, setOpen] = useState(false);
  const worked = !!agents && (agents.machines.size > 0 || agents.threads.size > 0);
  // Nothing was made yet: no numbers either, so no place is kept for them.
  const fresh = known && !projects.some((p) => p.resources.length > 0);
  // With nothing else on the page yet, each step says what it is, where the projects go.
  const whole = fresh && !numbers.value?.days.some((d) => d.runs > 0);
  /** All the headline counts: it says how things are once each was heard, and what it couldn't hear. Where nothing was made yet there's nothing to check. */
  const reads: [string, Answer][] = whole ? [] : [["Secrets", answerOf(found)], ["Alerts", told.Alerts], ["Previews", told.Previews], ["Requests", told.Requests], ["Requests", asksSaid], ["Reviews", answerOf(reviews)], ...(viewer.status === "signed_in" ? [["Problems", answerOf(problems)] as [string, Answer]] : []), ["Invites", invitesSaid], ["Agents", agentsSaid]];
  const unread = [...new Set(reads.flatMap(([name, said]) => (said === "lost" ? [name] : [])))];
  // Said once, it isn't taken back while something is heard anew.
  const [sure, setSure] = useState<string>();
  const all = whole || reads.every(([, said]) => said === "here");
  if (known && !whole && all && sure !== desk.id) setSure(desk.id);
  const checking = sure !== desk.id && reads.some(([, said]) => said === "coming");
  // Only looking at somebody's project is no start of their own, and what's broken there is nothing they can mend.
  const theirs = projects.filter((p) => p.role !== "viewer");
  const theirWants = wants.filter((w) => !w.watched);
  const needed = theirWants.length > 0;
  const lines = useLinesPlace<HTMLUListElement>(`${desk.id}/wants`, wants.map((w) => w.text).join("\n"), known && !ws.coming && (all || sure === desk.id), fresh ? 0 : NOTES);
  const counted = needed ? theirWants : wants;
  const steps = nextSteps(projects, inventory, worked || (!owners.length && !!me && !desk.all.length) || !!bots?.length || !!numbers.value?.days.some((d) => d.runs > 0), ws.kinds.has("service"));
  // Only once it's known what's there, so no step that's done stands there open for a moment.
  const [code, ran] = [steps.some((s) => s.key === "repo" && s.done) || !(ws.coming?.has("repo") || ws.coming?.has("service")), numbers.value !== undefined || fresh || worked || nobody];
  const done = known && code && ran ? steps.every((s) => s.done) : undefined;
  const setUp = useSetUp(desk.id, done);
  // An empty project is where the next thing goes.
  const emptiest = theirs.find((p) => !p.resources.length) ?? theirs[0];
  // `?ci` opens CI's setup. Kept after, so it closes as it opened.
  const asksCi = useLocation({ select: (l) => "ci" in (l.search as object) });
  const [setsCi, setSetsCi] = useState(false);
  if (asksCi && !setsCi && owners.length) setSetsCi(true);
  const act = {
    project: { label: "New project", run: openNewProject },
    repo: emptiest ? { label: `Add it to ${emptiest.name}`, href: `/dashboard/projects/${emptiest.id}?add=${ws.kinds.has("service") ? "service" : "repo"}` } : { label: "New project", run: openNewProject },
    agent: { label: "Open agents", run: () => showAgents({ kind: "canvas" }, agentsOf) },
  };

  return (
    <AppShell crumb={<HomeCrumb />} crumbOnPhone={orgs.scope === "personal"} actions={<HomeActions connected={!known || !projects.length || steps.some((s) => s.key === "agent" && s.done)} />}>
      <div className="@container flex flex-col gap-7">
        <div>
          <HomeWhose />
          <h1 className="mt-2 min-h-[35px] text-[28px] leading-tight font-semibold tracking-[-0.045em] text-balance">
            {!known ? (
              <span className="sr-only">Home</span>
            ) : (
              // Most of it answers before anybody could read that it hasn't.
              <span key={String(checking || !!late.length)} className={checking || late.length ? "arrive" : ""} style={{ animationDelay: "0.6s" }}>
                {headline(counted.reduce((n, w) => n + (w.n ?? 1), 0), { more: counted.some((w) => w.more) || unread.length > 0, fresh: whole, needed, checking, late, lost: [...lost, ...unread] })}
              </span>
            )}
          </h1>
          {/* As high as the last time until everything has answered, so nothing under it moves when it has. */}
          <ul ref={lines} suppressHydrationWarning className="flex flex-wrap content-start gap-2 not-empty:pt-7 not-empty:pb-1">
            <Wants all={first} agentsOf={agentsOf} />
            {rest.length > 0 && (
              <li className="arrive">
                <button type="button" aria-expanded={open} aria-controls="home-rest" onClick={() => setOpen(!open)} className={`${PILL} border-line-2 text-muted hover:text-fg`}>
                  {open ? "Show fewer" : `${rest.length} more`}
                </button>
              </li>
            )}
          </ul>
          <NotesPlace />
          {/* A list of its own: how high it is says nothing of the next visit, which starts without it. */}
          {open && rest.length > 0 && (
            <ul id="home-rest" className="flex flex-wrap gap-2 py-1">
              <Wants all={rest} agentsOf={agentsOf} />
            </ul>
          )}
        </div>

        {/* An open daemon has nobody whose numbers these would be. */}
        {(me || viewer.status === "checking") && (
          <Suspense fallback={!fresh && <NumbersComing scope={desk.id} />}>
            <NumbersPanel numbers={numbers} money={money} known={known} fresh={fresh} scope={desk.id} />
          </Suspense>
        )}

        {known && !whole && (
          <StepsLine key={desk.id} part={`${desk.id}/steps`} over={setUp} waits={done === undefined} sure={steps.some((s) => !s.done && { project: true, repo: code, agent: ran }[s.key])} lost={code && !!numbers.error && numbers.value === undefined} steps={steps} act={act} />
        )}

        {ws.status === "error" && <LoadFailed what="Projects" error={ws.error ?? "unknown error"} onRetry={() => void loadWorkspace()} />}
        <Suspense>
          {/* In one column the month comes right after the projects. With nothing for the second one, there's one. */}
          <div data-read={(money.lost || money.value !== undefined) && (numbers.value !== undefined || numbers.error) && billing.status !== "loading" ? "" : undefined} className="grid gap-x-14 gap-y-10 border-t border-line pt-7 empty:hidden @4xl:grid-cols-[minmax(0,1fr)_minmax(0,340px)] @4xl:data-read:has-[>:last-child:empty]:grid-cols-1">
            <div className="contents min-w-0 flex-col gap-10 empty:hidden @4xl:@container @4xl:flex">
              {whole && done === false && !setUp && <NextSteps steps={steps} act={act} whole />}
              {known && <ProjectsPanel key={desk.id} listed={listed} needs={needs} ws={ws} spent={money.lost ? (money.value ?? null) : money.value} lost={money.lost} expects={money.expects} scope={desk.id} />}
              {ws.status !== "loading" && (
                <Later key={`bots ${desk.id}`} part={`${desk.id}/bots`} title="Your bots" n={bots && bots.length} row="h-13 border-t border-line">
                  <BotsPanel bots={bots ?? []} />
                </Later>
              )}
              {known && <FleetPanel key={`all ${desk.id}`} ws={ws} projects={projects} inventory={inventory} branches={ws.coming ? 0 : context.branches} scope={desk.id} />}
              {known && <LoosePanel key={`loose ${desk.id}`} loose={context.loose} coming={!!ws.coming} scope={desk.id} />}
            </div>
            <div className="contents min-w-0 flex-col gap-10 empty:hidden @4xl:flex">
              {/* With the projects, which stand above it where there's one column. */}
              {known && <MonthPanel key={desk.id} spent={money.lost ? (money.value ?? null) : money.value} lost={money.lost} again={money.again} expects={money.expects} asked={ws.days !== undefined} billing={billing} scope={desk.id} bills={billable(projects)} closed={ws.refused} />}
              {known && owners.length > 0 && <HomeCi key={`ci ${desk.id}`} owners={owners} projects={projects} scope={desk.id} />}
              {ws.status !== "loading" && (
                <Later key={`models ${desk.id}`} part={`${desk.id}/models`} title="Models" n={models && Math.min(models.length, MODELS)} row="h-[31px] pb-3">
                  <ModelsPanel models={models ?? []} />
                </Later>
              )}
            </div>
          </div>
        </Suspense>
      </div>

      {/* Found after the page shows (nothing when none), so below everything that's already there. */}
      <Suspense>{secrets.length > 0 && <SecretsToFix projects={secrets} to={putRight} />}</Suspense>
      <Suspense>{setsCi && <HomeCiSetup owners={owners} />}</Suspense>
      <Suspense>
        <RecentlyDeleted desk={desk} />
      </Suspense>
      <Suspense>{viewer.status === "signed_in" && viewer.user && <GetApp />}</Suspense>
    </AppShell>
  );
}

const SET_UP = "roll.home.set-up";
/**
 * Whether the first steps are behind this context (`done`: every one is, undefined while that isn't
 * known). Kept in this browser, so deleting the only repository later doesn't start them again.
 */
function useSetUp(scope: string, done: boolean | undefined): boolean {
  const [over, set] = useState<string[]>(() => {
    try {
      return (localStorage.getItem(SET_UP) ?? "").split(" ");
    } catch {
      // No storage (a private window, or the server): as what's there says.
      return [];
    }
  });
  useEffect(() => {
    if (!done || over.includes(scope)) return;
    const all = [...over.filter(Boolean), scope];
    set(all);
    try {
      localStorage.setItem(SET_UP, all.join(" "));
    } catch {}
  }, [done, over, scope]);
  return !!done || over.includes(scope);
}

const AGENTS = "agents";
const TONE = { danger: ["border-danger/35 text-danger", "bg-danger"], accent: ["border-accent/35 text-accent", "bg-accent"], plain: ["border-line-2 text-soft", "bg-subtle"] };
const PILL = "flex min-h-8 items-center gap-2 rounded-[16px] border px-3.5 py-1 text-[13px] leading-[18px] wrap-anywhere transition-colors duration-150 hover:bg-fg/[0.04]";

/** What needs somebody, a line each, straight to where it's done. */
const Wants = ({ all, agentsOf }: { all: readonly Attention[]; agentsOf?: string }) =>
  all.map((w) => (
    <li key={w.key} className="arrive min-w-0">
      {w.key === AGENTS ? (
        <button type="button" onClick={() => showAgents({ kind: "canvas" }, agentsOf)} className={`${PILL} ${TONE.accent[0]}`}>
          <i aria-hidden className="size-1.5 rounded-full shadow-[inset_0_0_0_1.5px_var(--accent)]" />
          {w.text}
        </button>
      ) : (
        <Link href={w.href} className={`${PILL} ${TONE[w.tone][0]}`}>
          <i aria-hidden className={`size-1.5 shrink-0 rounded-full ${TONE[w.tone][1]}`} />
          {w.text}
        </Link>
      )}
    </li>
  ));

/** A database's leaked password is reset on its own page. One that's in no project comes with no project, to roll's admins only. */
const putRight = (project: string, { resource }: ProjectFindings["findings"][number]) => (resource ? cardHref(project, `${resource.kind}:${resource.ref}`, { ...resetAt(resource), branch: resource.branch }) : cardHref(project, "secrets"));
/** Those count at the top too: a project's are in its own pill, and nobody else would hear of these. */
const leakedPills = (found: ProjectFindings[]): Attention[] => found.filter((p) => !p.project).flatMap((p) => p.findings.flatMap((f) => (f.resource ? [{ key: `leaked:${f.resource.kind}:${f.key}`, tone: "danger" as const, text: `${f.resource.name}: password leaked`, href: putRight("", f) }] : [])));

/** Secrets that need fixing now (open critical and serious findings: leaked, expired, missing, exposed…), in the projects this context shows. */
function secretsToFix(all: ProjectFindings[], shows: (project: string) => boolean): ProjectFindings[] {
  return all.map((p) => ({ ...p, findings: toFix(p.findings) })).filter((p) => p.findings.length && (!p.project || shows(p.project)));
}
