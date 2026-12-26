import { KeyRound } from "lucide-react";
import { Suspense, useEffect, useState } from "react";
import { Link } from "@/components/link";
import { showAgents } from "@/lib/agents-surface";
import { type Attention, changePills, headline, KIND_ORDER, nextSteps } from "@/lib/home-overview";
import { approvalPills, invitePills, NOTHING, pills, reviewPills, useInviteAsks, useNeedsSaid, useNeedsYou, useReviews } from "@/lib/home-waiting";
import { type Answer, answerOf } from "@/lib/known";
import type { ProjectFindings } from "@roll/secrets/types";
import { toFix } from "@/lib/secrets-health";
import { loadWorkspace, useWorkspace } from "@/lib/workspace-store";
import { useInPlace, useLinesPlace } from "@/lib/kept-place";
import { inContext, projectInScope, useOrgs } from "@/lib/org-scope";
import { productName } from "@/lib/access-approvals";
import { KIND_PRODUCT } from "@/lib/workspace-resources";
import { useContextBilling } from "@/lib/billing-summary";
import { useWaiting } from "../access/use-waiting";
import { askHref } from "../access/waiting";
import { AppShell } from "../app-shell";
import { onDemand } from "../on-demand";
import { cardHref } from "../resource/address";
import { fixPills, useFindings, useToFix } from "./to-fix";
import { LoadFailed } from "../loading";
import { threadsOf, useAgentsSaid } from "./agents";
import { HomeActions, HomeCrumb } from "./home-bar";
import { Later, NextSteps, NOTES, NotesPlace, NumbersComing, StepsLine } from "./home-parts";
import { openNewProject } from "./new-project-open";
import { ISSUE_TITLE, resetAt } from "@/lib/secrets-issues";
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
 * costs, and the resources by product. In the person's own view it's everything they reach, in an
 * org's the org's. It's to read: bots, projects and agents are opened in the sidebar. A panel with
 * nothing in it isn't there. The page lays itself out by its own width, which a bot's panel beside
 * it narrows.
 */
export function Home() {
  // Signed in through GitHub, Google or SSO from an OAuth client's or a device's page, whose long
  // address the provider's return couldn't carry: back to it, which takes the address as it opens.
  useEffect(() => {
    const to = peekReturn();
    if (to) window.location.replace(to);
  }, []);
  const ws = useWorkspace();
  const orgs = useOrgs();
  const personal = orgs.scope === "personal";
  // The switcher's context (lib/org-scope.ts): an org's Home reads the org's alone. What a person
  // pays for is still their own projects', not their orgs'.
  const context = inContext(ws.projects, ws.inventory, orgs.scope);
  const listed = useProjectList().projects.filter((r) => personal || projectInScope(r.project, orgs.scope));
  const projects = listed.map((r) => r.project);
  const inventory = personal ? ws.inventory : context.inventory;
  const billing = useContextBilling();
  const { data: agents, said: agentsSaid } = useAgentsSaid();
  const viewer = useViewer();
  const me = viewer.status === "signed_in" ? viewer.handle : null;
  const org = personal ? null : (orgs.orgs.find((o) => o.id === orgs.scope)?.name ?? null);
  // Everyone whose agents and spend count here: the org, or the viewer and every org they're in.
  const owners = personal ? (orgs.status === "loading" ? [] : [...(me ? [me] : []), ...orgs.orgs.map((o) => o.name)]) : org ? [org] : [];
  const numbers = useNumbers(owners, me);
  /** An open daemon has no one whose agents ran. */
  const nobody = !owners.length && orgs.status !== "loading" && viewer.status !== "checking";
  const models = numbers.value ? numbers.value.models : numbers.error ? null : numbers.value === null || nobody ? [] : undefined;
  const money = useMoney({ ws, projects, scope: orgs.scope, account: viewer.status === "signed_in" ? (viewer.user?.id ?? null) : null, orgs: orgs.orgs, owners, me, billing });
  const roster = useRoster();
  const bots = useBotDays(personal ? roster.bots : roster.bots.filter((r) => r.bot.owner === org), roster.read, orgs.scope);
  const known = ws.status === "ready";
  /** The products in these projects that haven't answered yet, and those that couldn't be read: nothing here speaks for them. */
  const silent = (late: boolean) => (known ? [...new Set(KIND_ORDER.flatMap((k) => (ws.unread?.has(k) && !!ws.coming?.has(k) === late && projects.some((p) => p.resources.some((r) => r.kind === k)) ? [productName(KIND_PRODUCT[k])] : [])))] : []);
  const [late, lost] = [silent(true), silent(false)];
  const needs = useNeedsYou();
  const told = useNeedsSaid();
  const reviews = useReviews();
  const { invites, said: invitesSaid } = useInviteAsks();
  // The same ones the top bar's button counts, so its number is a part of the headline's.
  const { requests: asks, said: asksSaid } = useWaiting();
  const line = useAskLine(asks.length > 0);
  const found = useFindings(0);
  const secrets = secretsToFix(found.value ?? [], (project) => personal || context.shows(project));
  // The same ones a project's header and its row in the sidebar count.
  const fixes = useToFix();
  // What's broken, then what waits for a yes, then the rest: a stable sort keeps each project's order.
  const wants = useInPlace(
    !known
      ? []
      : [
          ...projects.flatMap((p) => fixPills(p, fixes(p.id))),
          ...leakedPills(secrets),
          ...changePills(projects, inventory),
          ...approvalPills(asks.map((a) => ({ id: a.id, text: line?.(a, ws) ?? `${a.grant_name} needs your approval`, href: askHref(a) }))),
          ...projects.flatMap((p) => pills(p, needs.get(p.id) ?? NOTHING)),
          ...reviewPills(reviews.value ?? []),
          ...invitePills(invites),
        ].sort((a, b) => ORDER[a.tone] - ORDER[b.tone]),
  );
  const threads = agents ? threadsOf(agents) : [];
  const waiting = threads.filter((t) => t.status === "waiting").length;
  const worked = !!agents && (agents.machines.size > 0 || agents.threads.size > 0);
  // Nothing was made yet: no numbers either, so no place is kept for them.
  const fresh = known && !projects.some((p) => p.resources.length > 0);
  // With nothing else on the page yet, each step says what it is, where the projects go.
  const whole = fresh && !numbers.value?.days.some((d) => d.runs > 0);
  /** All the headline counts: it says how things are once each was heard, and what it couldn't hear. Where nothing was made yet there's nothing to check. */
  const reads: [string, Answer][] = whole ? [] : [["Secrets", answerOf(found)], ["Alerts", told.Alerts], ["Previews", told.Previews], ["Requests", told.Requests], ["Requests", asksSaid], ["Reviews", answerOf(reviews)], ["Invites", invitesSaid], ["Agents", agentsSaid]];
  const unread = [...new Set(reads.flatMap(([name, said]) => (said === "lost" ? [name] : [])))];
  // Said once, it isn't taken back while something is heard anew.
  const [sure, setSure] = useState<string>();
  const all = whole || reads.every(([, said]) => said === "here");
  if (known && !whole && all && sure !== orgs.scope) setSure(orgs.scope);
  const checking = sure !== orgs.scope && reads.some(([, said]) => said === "coming");
  // Only looking at somebody's project is no start of their own, and what's broken there is nothing they can mend.
  const theirs = projects.filter((p) => p.role !== "viewer");
  const watched = new Set(projects.flatMap((p) => (p.role === "viewer" ? [`fix:${p.id}`] : [])));
  const theirWants = wants.filter((w) => !watched.has(w.key));
  const needed = waiting > 0 || theirWants.length > 0;
  const lines = useLinesPlace<HTMLUListElement>(`${orgs.scope}/wants`, [...(waiting ? [waiting] : []), ...wants.map((w) => w.text)].join("\n"), known && !ws.coming && (all || sure === orgs.scope), fresh ? 0 : NOTES);
  const counted = needed ? theirWants : wants;
  const steps = nextSteps(projects, inventory, worked || !!bots?.length || !!numbers.value?.days.some((d) => d.runs > 0), ws.kinds.has("service"));
  // Only once it's known what's there, so no step that's done stands there open for a moment.
  const [code, ran] = [steps.some((s) => s.key === "repo" && s.done) || !(ws.coming?.has("repo") || ws.coming?.has("service")), numbers.value !== undefined || fresh || worked || nobody];
  const done = known && code && ran ? steps.every((s) => s.done) : undefined;
  const setUp = useSetUp(orgs.scope, done);
  // An empty project is where the next thing goes.
  const emptiest = theirs.find((p) => !p.resources.length) ?? theirs[0];
  const act = {
    project: { label: "New project", run: openNewProject },
    repo: emptiest ? { label: `Add it to ${emptiest.name}`, href: `/dashboard/projects/${emptiest.id}?add=${ws.kinds.has("service") ? "service" : "repo"}` } : { label: "New project", run: openNewProject },
    agent: { label: "Open agents", run: () => showAgents({ kind: "canvas" }) },
  };

  return (
    <AppShell wide crumb={<HomeCrumb />} actions={<HomeActions connected={!known || !projects.length || steps.some((s) => s.key === "agent" && s.done)} />}>
      <div className="@container flex flex-col gap-7">
        <div>
          <h1 className="mt-2 min-h-[35px] text-[28px] leading-tight font-semibold tracking-[-0.045em] text-balance">
            {!known ? (
              <span className="sr-only">Home</span>
            ) : (
              // Most of it answers before anybody could read that it hasn't.
              <span key={String(checking || !!late.length)} className={checking || late.length ? "arrive" : ""} style={{ animationDelay: "0.6s" }}>
                {headline(counted.reduce((n, w) => n + (w.n ?? 1), waiting), { more: counted.some((w) => w.more) || unread.length > 0, fresh: whole, needed, checking, late, lost: [...lost, ...unread] })}
              </span>
            )}
          </h1>
          {/* As high as the last time until everything has answered, so nothing under it moves when it has. */}
          <ul ref={lines} suppressHydrationWarning className="flex flex-wrap content-start gap-2 not-empty:pt-7 not-empty:pb-1">
            {waiting > 0 && (
              <li className="arrive">
                <button onClick={() => showAgents({ kind: "canvas" })} className={`${PILL} border-accent/35 text-accent`}>
                  <i aria-hidden className="size-1.5 rounded-full shadow-[inset_0_0_0_1.5px_var(--accent)]" />
                  {waiting} {waiting === 1 ? "agent is" : "agents are"} waiting for you
                </button>
              </li>
            )}
            {wants.map((w) => (
              <li key={w.key} className="arrive min-w-0">
                <Link href={w.href} className={`${PILL} ${TONE[w.tone][0]}`}>
                  <i aria-hidden className={`size-1.5 shrink-0 rounded-full ${TONE[w.tone][1]}`} />
                  {w.text}
                </Link>
              </li>
            ))}
          </ul>
          <NotesPlace />
        </div>

        {/* An open daemon has nobody whose numbers these would be. */}
        {(me || org || viewer.status === "checking") && (
          <Suspense fallback={!fresh && <NumbersComing scope={orgs.scope} />}>
            <NumbersPanel numbers={numbers} money={money} known={known} fresh={fresh} scope={orgs.scope} />
          </Suspense>
        )}

        {known && !whole && (
          <StepsLine key={orgs.scope} part={`${orgs.scope}/steps`} over={setUp} waits={done === undefined} sure={steps.some((s) => !s.done && { project: true, repo: code, agent: ran }[s.key])} lost={code && !!numbers.error && numbers.value === undefined} steps={steps} act={act} />
        )}

        {ws.status === "error" && <LoadFailed what="Projects" error={ws.error ?? "unknown error"} onRetry={() => void loadWorkspace()} />}
        <Suspense>
          {/* In one column the month comes right after the projects. With nothing for the second one, there's one. */}
          <div data-read={(money.lost || money.value !== undefined) && (numbers.value !== undefined || numbers.error) && billing.status !== "loading" ? "" : undefined} className="grid gap-x-14 gap-y-10 border-t border-line pt-7 empty:hidden @4xl:grid-cols-[minmax(0,1fr)_minmax(0,340px)] @4xl:data-read:has-[>:last-child:empty]:grid-cols-1">
            <div className="contents min-w-0 flex-col gap-10 empty:hidden @4xl:@container @4xl:flex">
              {whole && done === false && !setUp && <NextSteps steps={steps} act={act} whole />}
              {known && <ProjectsPanel key={orgs.scope} listed={listed} needs={needs} ws={ws} spent={money.lost ? (money.value ?? null) : money.value} lost={money.lost} expects={money.expects} scope={orgs.scope} />}
              {ws.status !== "loading" && (
                <Later key={`bots ${orgs.scope}`} part={`${orgs.scope}/bots`} title="Your bots" n={bots && bots.length} row="h-13 border-t border-line">
                  <BotsPanel bots={bots ?? []} />
                </Later>
              )}
              {known && <FleetPanel key={`all ${orgs.scope}`} ws={ws} projects={projects} inventory={inventory} branches={ws.coming ? 0 : context.branches} scope={orgs.scope} />}
              {known && <LoosePanel key={`loose ${orgs.scope}`} loose={context.loose} coming={!!ws.coming} scope={orgs.scope} />}
            </div>
            <div className="contents min-w-0 flex-col gap-10 empty:hidden @4xl:flex">
              {/* With the projects, which stand above it where there's one column. */}
              {known && <MonthPanel key={orgs.scope} spent={money.lost ? (money.value ?? null) : money.value} lost={money.lost} again={money.again} expects={money.expects} asked={ws.days !== undefined} billing={billing} scope={orgs.scope} bills={billable(projects)} closed={ws.refused} />}
              {ws.status !== "loading" && (
                <Later key={`models ${orgs.scope}`} part={`${orgs.scope}/models`} title="Models" n={models && Math.min(models.length, MODELS)} row="h-[31px] pb-3">
                  <ModelsPanel models={models ?? []} />
                </Later>
              )}
            </div>
          </div>
        </Suspense>
      </div>

      {/* Found after the page shows (nothing when none), so below everything that's already there. */}
      <SecretsToFix projects={secrets} />
      <Suspense>
        <RecentlyDeleted scope={orgs.scope} />
      </Suspense>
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

const ORDER = { danger: 0, accent: 1, plain: 2 };
const TONE = { danger: ["border-danger/35 text-danger", "bg-danger"], accent: ["border-accent/35 text-accent", "bg-accent"], plain: ["border-line-2 text-soft", "bg-subtle"] };
const PILL = "flex min-h-8 items-center gap-2 rounded-[16px] border px-3.5 py-1 text-[13px] leading-[18px] wrap-anywhere transition-colors duration-150 hover:bg-fg/[0.04]";

/** A database's leaked password is reset on its own page. One that's in no project comes with no project, to roll's admins only. */
const putRight = (project: string, { resource }: ProjectFindings["findings"][number]) => (resource ? cardHref(project, `${resource.kind}:${resource.ref}`, { ...resetAt(resource), branch: resource.branch }) : cardHref(project, "secrets"));
/** Those count at the top too: a project's are in its own pill, and nobody else would hear of these. */
const leakedPills = (found: ProjectFindings[]): Attention[] => found.filter((p) => !p.project).flatMap((p) => p.findings.flatMap((f) => (f.resource ? [{ key: `leaked:${f.resource.kind}:${f.key}`, tone: "danger" as const, text: `${f.resource.name}: password leaked`, href: putRight("", f) }] : [])));

/** Secrets that need fixing now (open critical and serious findings: leaked, expired, missing, exposed…), in the projects this context shows. */
function secretsToFix(all: ProjectFindings[], shows: (project: string) => boolean): ProjectFindings[] {
  return all.map((p) => ({ ...p, findings: toFix(p.findings) })).filter((p) => p.findings.length && (!p.project || shows(p.project)));
}

/** Each of them by name: nothing when there are none. */
function SecretsToFix({ projects: mine }: { projects: ProjectFindings[] }) {
  if (!mine.length) return null;
  return (
    <section className="arrive mt-10">
      <h2 className="text-[17px] font-semibold tracking-[-0.03em]">Secrets to fix</h2>
      <div className="mt-3 divide-y divide-line rounded-xl border border-line-2 bg-sheet">
        {mine.map((p) =>
          p.findings.slice(0, 5).map((f) => (
            <Link
              key={`${p.project}/${f.environment}/${f.path}/${f.key}/${f.issue}`}
              href={putRight(p.project, f)}
              className="flex flex-wrap items-center gap-x-3 gap-y-1 px-5 py-3 text-[13px] transition-colors hover:bg-fg/[0.03]"
            >
              <KeyRound className="size-3.5 text-muted" />
              <span className="min-w-0 wrap-anywhere text-fg">{p.project_name || "In no project"}</span>
              <span className="min-w-0 font-mono wrap-anywhere text-muted">{f.resource?.name ?? f.key}</span>
              <span className="text-subtle">{f.environment}</span>
              {/* What it is, as Health calls it, then roll's detail: never the issue's id. */}
              <span className="flex min-w-0 max-w-full items-baseline gap-2 text-[12.5px] sm:ml-auto">
                <span className="shrink-0 text-danger">{ISSUE_TITLE[f.issue] ?? f.issue}</span>
                {f.detail && <span title={f.detail} className="min-w-0 wrap-anywhere text-muted sm:truncate">{f.detail}</span>}
              </span>
            </Link>
          )),
        )}
      </div>
    </section>
  );
}

