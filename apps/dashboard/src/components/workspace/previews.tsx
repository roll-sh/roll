import { ExternalLink, GitBranch, MessageSquare, MonitorPlay, Settings2 } from "lucide-react";
import { Suspense, useEffect, useMemo, useRef, useState } from "react";
import { SkeletonList } from "../loading";
import { counts, matches, openNotes, SHOW_LABEL, type PreviewShow } from "@/lib/preview-filter";
import { checkSummary, openUrl, previewsApi, screenshotUrl, type Preview, type PreviewSettings, type PreviewUsage } from "@/lib/previews-api";
import type { WorkspaceProject } from "@/lib/workspace-api";
import { resourceKey, type ResourceView } from "@/lib/workspace-resources";
import { Inspector } from "./inspector";
import { SuggestPreview } from "./preview-suggest";
import type { PreviewFeedback } from "./preview-feedback";
import { ProjectNotes } from "./preview-notes";
import { ProjectSessions } from "./preview-sessions";
import { errorText, host, money, previewOf, since, STATE_LABEL, StateDot, usePreviewMark, usePreviews } from "./previews-common";
import { Connecting } from "../ui";
import { whenOpened } from "../lazy-dialogs";
import { onDemand, useWarm } from "../on-demand";

// A preview's sheet and the project's preview rules open on a click: their code (the sheet's
// replay player, apps' and secrets' clients) loads once the list is up and the browser idle, or
// on first opening, not with the list.
const PreviewSheet = onDemand(() => import("./preview-sheet").then((m) => m.PreviewSheet));
const PreviewSettingsDialog = whenOpened(() => import("./preview-settings").then((m) => m.PreviewSettingsDialog), (p) => p.open);
const SHEET = [PreviewSheet];

const btn =
  "flex h-7 items-center gap-1.5 rounded-md border border-line-2 bg-raised px-2.5 text-[12px] font-medium whitespace-nowrap inset-shadow-highlight transition-colors hover:border-line-3 disabled:opacity-50";
const field = "h-8 rounded-lg border border-line-2 bg-canvas px-2.5 text-[12.5px] outline-none transition-colors focus:border-accent/60";

/** A parent resource's name by `"<kind>:<ref>"`, from the canvas's inventory. */
export function resourceNames(project: WorkspaceProject, inventory: Map<string, ResourceView>) {
  return new Map(project.resources.map((r) => [resourceKey(r), inventory.get(resourceKey(r))?.name ?? r.ref]));
}

/**
 * `/dashboard/projects/$id/previews`: the project's previews (a copy of the project per change),
 * what they cost, the rules that make them, and a preview of any branch.
 */
export function ProjectPreviews({
  project,
  inventory,
  open: initial,
  go,
  notes: notesFirst,
  show: showFirst,
  feedback,
  resolve,
  reviewPage,
  onFeedbackPosted,
  session: linked,
  onSessionClosed,
}: {
  project: WorkspaceProject;
  inventory: Map<string, ResourceView>;
  open?: string;
  go?: string;
  /** Open on the project's notes rather than its previews (`?view=notes`). */
  notes?: boolean;
  /** The list's filter to open on (`?show=you`: Home's "previews need you"). */
  show?: PreviewShow;
  /** A note from a preview page's feedback button, for the preview `open` names. */
  feedback?: PreviewFeedback;
  /** A note a preview page's Resolve names (its review id), for the preview `open` names. */
  resolve?: string;
  /** The page a preview page's Review opened roll for (its key), for the preview `open` names. */
  reviewPage?: string;
  /** The note was posted: drop it from the address, so it isn't offered again. */
  onFeedbackPosted?: () => void;
  /** A kept session a link names (`?session=…&of=…&at=…`): the sessions open on its player. */
  session?: { session: string; of: string; at?: number };
  /** Its player was closed: drop it from the address. */
  onSessionClosed?: () => void;
}) {
  const { list, error, reload, put } = usePreviews(project.id);
  useWarm(SHEET, !!list);
  const [openId, setOpenId] = useState<string | null>(initial ?? null);
  const [text, setText] = useState("");
  const [show, setShow] = useState<PreviewShow>(showFirst ?? "all");
  // The project's open notes in the list's place, and the one whose thread the sheet shows.
  const [inNotes, setInNotes] = useState(!!notesFirst);
  // The project's kept sessions in the list's place (as its notes are).
  const [inSessions, setInSessions] = useState(!!linked);
  const listing = !inNotes && !inSessions;
  const [picked, setPicked] = useState<{ preview: string; note: string } | null>(null);
  const [resolved, setResolved] = useState(0);
  const [settings, setSettings] = useState<PreviewSettings | null>(null);
  const [settingsError, setSettingsError] = useState<string | null>(null);
  const [rules, setRules] = useState(false);
  const [branching, setBranching] = useState(false);
  const [usage, setUsage] = useState<PreviewUsage | null>(null);

  const repos = useMemo(() => project.resources.filter((r) => r.kind === "repo").map((r) => r.ref), [project.resources]);
  const data = useMemo(() => project.resources.filter((r) => r.kind !== "repo"), [project.resources]);
  const names = useMemo(() => resourceNames(project, inventory), [project, inventory]);
  const listed = list?.find((p) => p.id === openId) ?? null;
  // The list is light (counts only): the sheet reads the preview's own view, again whenever the
  // list says it changed, and shows the list's until that's in.
  const [full, setFull] = useState<Preview | null>(null);
  useEffect(() => {
    if (!listed) return setFull(null);
    let live = true;
    previewsApi.get(listed.id).then(
      (p) => live && setFull(p),
      () => {},
    );
    return () => {
      live = false;
    };
  }, [listed?.id, listed?.updated_at, listed?.screenshot_at, listed?.state]);
  const opened = listed && full && full.id === listed.id && full.updated_at >= listed.updated_at ? full : listed;
  const act = usePreviewMark(opened ? [opened] : list);
  // Every preview's open notes together, and those nobody has answered: the Notes button's count.
  const noted = (list ?? []).map(openNotes).reduce((a, n) => ({ open: a.open + n.open, unanswered: a.unanswered + n.unanswered }), { open: 0, unanswered: 0 });
  // The note the sheet shows: the address's (a preview page's Reply or Resolve), else the one picked here.
  const fromAddress = !!opened && opened.id === initial && !!resolve;
  const thread = fromAddress ? resolve : opened && picked?.preview === opened.id ? picked.note : undefined;

  useEffect(() => setOpenId(initial ?? null), [initial]);
  // `&go=<service>`: on to that service's link, once (the preview's own 401 page sends here).
  const went = useRef(false);
  useEffect(() => {
    if (!go || went.current) return;
    const svc = opened?.services.find((s) => s.name === go);
    const url = svc && openUrl(svc);
    if (url) {
      went.current = true;
      window.location.assign(url);
    }
  }, [go, opened]);
  useEffect(() => {
    previewsApi.settings(project.id).then(setSettings, (e) => setSettingsError(errorText(e)));
  }, [project.id]);
  // The total follows the list (a new, slept or deleted preview changes it).
  useEffect(() => {
    if (list) previewsApi.usage(project.id).then(setUsage, () => {});
  }, [project.id, list]);

  const turnOn = async () => {
    try {
      setSettings(await previewsApi.putSettings(project.id, { enabled: true }));
    } catch (e) {
      setSettingsError(errorText(e));
    }
  };

  return (
    <>
      {/* On a wide screen the list makes room for the open sheet (340 px and its 8 px inset), so
          no row hides under it; on a narrow one the sheet covers the list, as a drawer does. */}
      <div className={`absolute inset-0 overflow-y-auto [scrollbar-width:thin] transition-[padding] duration-300 ease-drawer motion-reduce:transition-none ${opened ? "lg:pr-[356px]" : ""}`}>
        <div className="mx-auto w-full max-w-[960px] px-4 pt-5 pb-10">
          <header className="flex flex-wrap items-end gap-x-4 gap-y-3">
            {/* Room for the summary line: on a narrow screen the buttons go under it, not beside. */}
            <div className="min-w-0 flex-1 basis-[220px]">
              <h1 className="text-[18px] font-semibold tracking-[-0.045em]">Previews</h1>
              <p className="mt-0.5 font-mono text-[11px] text-subtle tabular-nums">
                {usage ? (
                  <>
                    {usage.previews} {usage.previews === 1 ? "preview" : "previews"} · {money(usage.month_to_date_usd)} this month · {money(usage.sleeping_usd_month)}/mo asleep ·{" "}
                    {money(usage.active_usd_hour)}/h active
                    {!!usage.max_usd_month && (
                      <span className={(usage.spent_usd_month ?? 0) >= usage.max_usd_month * 0.8 ? "text-danger" : undefined}>
                        {" "}
                        · {money(usage.spent_usd_month ?? 0)} of the {money(usage.max_usd_month)} budget
                        {(usage.spent_usd_month ?? 0) >= usage.max_usd_month ? ": new previews wait" : ""}
                      </span>
                    )}
                  </>
                ) : (
                  " "
                )}
              </p>
            </div>
            <div className="flex flex-wrap gap-1.5">
              <button
                className={`${btn} ${inNotes ? "border-line-3 bg-fg/[0.07]" : ""}`}
                onClick={() => {
                  setInNotes((n) => !n);
                  setInSessions(false);
                }}
                aria-pressed={inNotes}
                title={noted.open ? `${noted.open} open ${noted.open === 1 ? "note" : "notes"} on this project's previews${noted.unanswered ? `, ${noted.unanswered} nobody has answered` : ""}` : "The notes people left on this project's previews"}
              >
                <MessageSquare className="size-3.5" strokeWidth={1.5} />
                Notes
                {noted.open > 0 && <span className={`font-mono tabular-nums ${noted.unanswered ? "text-accent" : "text-subtle"}`}>{noted.open}</span>}
              </button>
              {(settings?.sessions?.on || linked) && (
                <button
                  className={`${btn} ${inSessions ? "border-line-3 bg-fg/[0.07]" : ""}`}
                  onClick={() => {
                    setInSessions((v) => !v);
                    setInNotes(false);
                  }}
                  aria-pressed={inSessions}
                  title="Team members' visits to this project's previews, kept when something went wrong on them"
                >
                  <MonitorPlay className="size-3.5" strokeWidth={1.5} />
                  Sessions
                </button>
              )}
              <button className={btn} onClick={() => setBranching((b) => !b)} aria-expanded={branching} disabled={!repos.length}>
                <GitBranch className="size-3.5" strokeWidth={1.5} />
                Preview a branch
              </button>
              <button className={btn} onClick={() => setRules(true)}>
                <Settings2 className="size-3.5" strokeWidth={1.5} />
                Rules
              </button>
            </div>
          </header>

          {settingsError && <p className="mt-4 rounded-lg border border-danger/40 bg-danger/10 px-3 py-2 text-[12px] text-danger">{settingsError}</p>}
          {settings && !settings.enabled && (
            <div className="rise mt-4 flex flex-wrap items-center gap-3 rounded-xl border border-line-2 bg-panel px-3 py-2.5 inset-shadow-highlight">
              <p className="min-w-0 flex-1 text-[12.5px] text-muted">
                Previews are off for {project.name}. Pull requests get none until they're on; you can still preview a branch.
              </p>
              <button onClick={turnOn} className="h-7 rounded-md bg-fg px-2.5 text-[12px] font-medium text-bg transition-opacity hover:opacity-90">
                Turn on
              </button>
            </div>
          )}

          {branching && (
            <BranchForm
              projectId={project.id}
              repos={repos}
              act={act}
              onDone={(p) => {
                setBranching(false);
                put(p);
                setOpenId(p.id);
              }}
              onCancel={() => setBranching(false)}
            />
          )}

          {error && !list && <p className="mt-4 rounded-lg border border-danger/40 bg-danger/10 px-3 py-2 text-[12px] text-danger">Previews didn't load: {error}</p>}
          {inNotes && (
            <ProjectNotes
              projectId={project.id}
              stamp={`${resolved}:${(list ?? []).map((p) => `${p.id}.${p.notes?.open ?? 0}.${p.notes?.unanswered ?? 0}`).join(",")}`}
              open={thread && opened ? { preview: opened.id, note: thread } : null}
              onOpen={(n) => {
                setPicked({ preview: n.preview, note: n.id });
                setOpenId(n.preview);
              }}
            />
          )}
          {inSessions && <ProjectSessions projectId={project.id} previews={list ?? []} onOpen={(id) => setOpenId(id)} linked={linked} onCloseLinked={onSessionClosed} />}
          {listing && list && list.length >= FILTER_FROM && <ListFilter list={list} text={text} show={show} onText={setText} onShow={setShow} />}
          {listing && list && list.length > 0 && (() => {
            // Filtered only once there are enough to need it (a short list is read at a glance).
            const shown = list.length >= FILTER_FROM ? list.filter((p) => matches(p, text, show)) : list;
            return shown.length ? (
              <ul className="mt-3 overflow-hidden rounded-xl border border-line-2 bg-panel inset-shadow-highlight" aria-label="Previews">
                {/* Those waiting for a visual review first (a stable sort keeps the rest newest first). */}
                {[...shown].sort((a, b) => Number(toReview(b)) - Number(toReview(a))).map((p) => (
                  <Row key={p.id} preview={p} open={p.id === openId} onOpen={() => setOpenId(p.id)} />
                ))}
              </ul>
            ) : (
              <p className="mt-4 text-[12.5px] text-subtle">
                No preview matches.{" "}
                <button
                  onClick={() => {
                    setText("");
                    setShow("all");
                  }}
                  className="text-accent hover:underline"
                >
                  Show all {list.length}
                </button>
              </p>
            );
          })()}
          {listing && list && list.length === 0 && <Empty projectId={project.id} repos={repos} onBranch={() => setBranching(true)} />}
          {listing && !list && !error && <div className="mt-6 text-[12.5px] text-subtle"><Connecting shape="lines" rows={2} label="Loading…" /></div>}
        </div>
      </div>

      <Inspector open={!!opened} onClose={() => setOpenId(null)}>
        {opened && (
          <Suspense
            fallback={
              <div aria-busy="true" className="p-3">
                <SkeletonList rows={4} />
              </div>
            }
          >
            <PreviewSheet
              key={opened.id}
              preview={opened}
              names={names}
              masked={new Map(Object.entries(settings?.masking ?? {}).map(([k, cols]) => [k, Object.keys(cols).length]))}
              act={act}
              onChange={(p) => {
                put(p);
                setFull(p);
              }}
              onClose={() => setOpenId(null)}
              feedback={opened.id === initial ? feedback : undefined}
              resolve={thread}
              reviewPage={opened.id === initial ? reviewPage : undefined}
              onFeedbackPosted={() => {
                // A note picked here was resolved: the notes and the rows' counts are read again.
                // One the address named is spent with its link.
                if (fromAddress || feedback) return onFeedbackPosted?.();
                setResolved((n) => n + 1);
                void reload();
              }}
            />
          </Suspense>
        )}
      </Inspector>

      <PreviewSettingsDialog
        projectId={project.id}
        resources={data}
        names={names}
        settings={settings}
        open={rules}
        onClose={() => setRules(false)}
        onSaved={(s) => {
          setSettings(s);
          void reload();
        }}
      />
    </>
  );
}

/** The list's filter shows once a project has this many previews. */
const FILTER_FROM = 4;

/** Search and state for a long list (Vercel's deployments list): every word matches a title,
 * branch, slug, repo or `#number`; the states show their counts. */
function ListFilter({ list, text, show, onText, onShow }: { list: Preview[]; text: string; show: PreviewShow; onText: (t: string) => void; onShow: (s: PreviewShow) => void }) {
  const n = counts(list);
  return (
    <div className="mt-4 flex flex-wrap items-center gap-2">
      <input
        value={text}
        onChange={(e) => onText(e.target.value)}
        placeholder="Filter by title, branch or #number"
        aria-label="Filter previews"
        className="h-7 w-[min(260px,100%)] rounded-md border border-line-2 bg-raised px-2 text-[12px] text-fg placeholder:text-subtle inset-shadow-highlight outline-none focus:border-accent/60"
      />
      <div className="flex flex-wrap items-center gap-1" role="group" aria-label="Show">
        {(Object.keys(SHOW_LABEL) as PreviewShow[])
          .filter((s) => s === "all" || n[s] > 0)
          .map((s) => (
            <button
              key={s}
              onClick={() => onShow(s)}
              aria-pressed={show === s}
              className={`h-7 rounded-md border px-2 text-[11.5px] transition-colors ${show === s ? "border-line-3 bg-fg/[0.07] text-fg" : "border-line-2 text-muted hover:text-fg"}`}
            >
              {SHOW_LABEL[s]} <span className="font-mono text-subtle">{n[s]}</span>
            </button>
          ))}
      </div>
    </div>
  );
}

/** Its pages differ from main's and nobody has accepted them yet (the `roll/visual` review). */
const toReview = (p: Preview) => p.visual_review?.state === "changed" && p.desired !== "deleted";

/** What the change's first page added against main (errors, broken links, accessibility and SEO
 * problems), so a list of previews can be scanned without opening each. */
function NewAgainstMain({ preview: p }: { preview: Preview }) {
  const { added } = checkSummary(p);
  if (!added || !p.base_change) return null;
  return (
    <span className="shrink-0 rounded border border-danger/40 px-1 text-[10.5px] text-danger" title={`Its first page has ${added} ${added === 1 ? "problem" : "problems"} ${p.base_change.branch}'s doesn't: open it for which`}>
      {added} new {added === 1 ? "problem" : "problems"}
    </span>
  );
}

/** The notes open on its pages, counted by the list itself: quiet, in the accent only while one
 * of them has no answer yet. */
function OpenNotes({ preview: p }: { preview: Preview }) {
  const { open, unanswered } = openNotes(p);
  if (!open) return null;
  return (
    <span
      className={`shrink-0 rounded border px-1 text-[10.5px] ${unanswered ? "border-accent/40 text-accent" : "border-line-2 text-muted"}`}
      title={`${open} open ${open === 1 ? "note" : "notes"} on its pages${unanswered ? `, ${unanswered} nobody has answered` : ""}: Notes lists them`}
    >
      <span className="font-mono tabular-nums">{open > 99 ? "99+" : open}</span> {open === 1 ? "note" : "notes"}
    </span>
  );
}

/** Rows' error counts in flight at once: a long list asks a few at a time, not one request per row together. */
const COUNTS_AT_ONCE = 3;
let countsRunning = 0;
const countsWaiting: (() => void)[] = [];

/** `read` once a slot is free (see {@link COUNTS_AT_ONCE}). */
async function inTurn<T>(read: () => Promise<T>): Promise<T> {
  if (countsRunning >= COUNTS_AT_ONCE) await new Promise<void>((go) => countsWaiting.push(go));
  countsRunning++;
  try {
    return await read();
  } finally {
    countsRunning--;
    countsWaiting.shift()?.();
  }
}

/** How many errors its services wrote in the last hour, read once its row is on screen while it runs or sleeps (counted only: the sheet's Errors tab lists them). */
function RecentErrors({ preview: p }: { preview: Preview }) {
  const [count, setCount] = useState(0);
  const [seen, setSeen] = useState(false);
  const ref = useRef<HTMLSpanElement>(null);
  const up = p.desired !== "deleted" && (p.state === "ready" || p.state === "sleeping");
  useEffect(() => {
    // Its row's line: this one's `contents` has no box of its own to intersect.
    const el = ref.current?.parentElement;
    if (seen || !el) return;
    if (typeof IntersectionObserver === "undefined") return setSeen(true);
    const io = new IntersectionObserver((entries) => entries.some((e) => e.isIntersecting) && setSeen(true));
    io.observe(el);
    return () => io.disconnect();
  }, [seen]);
  useEffect(() => {
    if (!up || !seen) {
      setCount(0);
      return;
    }
    let live = true;
    inTurn(() => (live ? previewsApi.errorCount(p.id, 60) : Promise.resolve({ count: 0, minutes: 60 }))).then(
      (r) => live && setCount(r.count),
      () => {},
    );
    return () => {
      live = false;
    };
  }, [p.id, up, seen]);
  return (
    <span ref={ref} className="contents">
      {count > 0 && (
        <span className="shrink-0 rounded border border-danger/40 px-1 font-mono text-[10.5px] text-danger tabular-nums" title={`${count} ${count === 1 ? "error" : "errors"} in its output in the last hour: open it for which`}>
          {count > 999 ? "999+" : count} {count === 1 ? "error" : "errors"}
        </span>
      )}
    </span>
  );
}

function Row({ preview: p, open, onOpen }: { preview: Preview; open: boolean; onOpen: () => void }) {
  const what = previewOf(p);
  return (
    <li className={`relative border-t border-line first:border-t-0 transition-colors ${open ? "bg-fg/[0.06] [&_.text-subtle]:text-muted" : "hover:bg-fg/[0.03]"}`}>
      <button onClick={onOpen} aria-label={`${p.title}: ${STATE_LABEL[p.state]}`} className="absolute inset-0 outline-none focus-visible:outline-2 focus-visible:outline-solid focus-visible:-outline-offset-2 focus-visible:outline-accent" />
      <div className="pointer-events-none relative px-3 py-2.5">
        <div className="flex items-center gap-2 text-[13px]">
          <StateDot state={p.state} />
          <span title={p.title} className="min-w-0 truncate font-medium text-soft">{p.title}</span>
          {what && <span className="shrink-0 font-mono text-[11px] text-muted">{what}</span>}
          {toReview(p) && (
            <span className="shrink-0 rounded border border-accent/40 px-1 text-[10.5px] text-accent" title={`Differs from ${p.visual_review?.branch} by ${Math.max(p.visual_review?.percent ?? 0, 0.1).toFixed(1)}%: waiting for a visual review`}>
              to review
            </span>
          )}
          <NewAgainstMain preview={p} />
          <OpenNotes preview={p} />
          <RecentErrors preview={p} />
          {p.reported_by && (
            <span className="shrink-0 rounded border border-line-2 px-1 text-[10.5px] text-muted" title={`${p.reported_by} reports this pull request (its roll/preview status and comment); this preview says nothing there`}>
              quiet
            </span>
          )}
          {p.baseline && (
            <span className="shrink-0 rounded border border-line-2 px-1 text-[10.5px] text-muted" title="roll keeps it to compare the project's pull requests with">
              baseline
            </span>
          )}
          <span title={p.repo} className="min-w-0 truncate font-mono text-[11px] text-subtle max-sm:hidden">{p.repo}</span>
          <span className="ml-auto shrink-0 text-[11px] text-subtle" title={new Date(p.last_active_at).toLocaleString()}>
            {p.state === "ready" || p.state === "sleeping" ? `${STATE_LABEL[p.state]} · ${since(p.last_active_at)}` : STATE_LABEL[p.state]}
          </span>
          {p.screenshot_at ? <Thumb id={p.id} at={p.screenshot_at} /> : null}
        </div>
        <div className="mt-1.5 flex flex-wrap items-center gap-x-3 gap-y-1 pl-3.5">
          {p.services.map((s) => (
            <a
              key={s.name}
              href={openUrl(s)}
              target="_blank"
              rel="noreferrer"
              className="pointer-events-auto flex min-h-6 min-w-0 items-center gap-1 font-mono text-[11px] text-accent hover:underline"
              aria-label={`Open ${s.name}`}
            >
              <span className="text-muted">{s.name}</span>
              <span className="max-w-[300px] truncate">{host(s.url)}</span>
              <ExternalLink className="size-3.5 shrink-0" strokeWidth={1.5} />
            </a>
          ))}
          {!p.services.length && <span className="text-[11px] text-subtle">{p.no_services ? `No services: ${p.no_services.why.replace(/^no services: /, "")}` : "No services"}</span>}
          <span className="ml-auto font-mono text-[10.5px] text-subtle tabular-nums">
            {money(p.cost.sleeping_usd_month)}/mo asleep · {money(p.cost.active_usd_hour)}/h active · {money(p.cost.month_to_date_usd)} so far
          </span>
        </div>
        {p.error && <p className="mt-1 truncate pl-3.5 text-[11.5px] text-danger">{p.error}</p>}
      </div>
    </li>
  );
}

/** The first service's page, small, beside the row (the preview's screenshot). */
function Thumb({ id, at }: { id: string; at: number }) {
  const [src, setSrc] = useState<string | null>(null);
  useEffect(() => {
    let url: string | null = null;
    let live = true;
    screenshotUrl(id).then(
      (u) => {
        url = u;
        if (live) setSrc(u);
        else URL.revokeObjectURL(u);
      },
      () => {},
    );
    return () => {
      live = false;
      if (url) URL.revokeObjectURL(url);
    };
  }, [id, at]);
  if (!src) return null;
  return <img src={src} alt="" className="h-9 w-14 shrink-0 rounded border border-line-2 object-cover object-top max-sm:hidden" />;
}

function Empty({ projectId, repos, onBranch }: { projectId: string; repos: string[]; onBranch: () => void }) {
  return (
    <div className="rise mt-10 grid place-items-center px-4 text-center">
      <span className="grid size-9 place-items-center rounded-lg border border-line-2 bg-raised inset-shadow-highlight">
        <GitBranch className="size-4" strokeWidth={1.5} />
      </span>
      <h2 className="mt-3 text-[15px] font-semibold tracking-[-0.03em]">No previews yet</h2>
      <p className="mt-1 max-w-[440px] text-[12.5px] text-muted">
        {repos.length ? (
          <>
            A pull request in <span className="font-mono text-soft">{repos.join(", ")}</span> gets its own copy of this project: every service at its head and a branch of
            every database, asleep when nobody looks.
          </>
        ) : (
          "Add a repository to this project: each pull request in it gets its own copy of the project, with a branch of every database."
        )}
      </p>
      {repos.length > 0 && (
        <p className="mt-2 max-w-[440px] text-[11.5px] text-subtle">
          Its services are the project's roll apps services, or a repo's <span className="font-mono">roll.toml</span> <span className="font-mono">[preview]</span>. A repo with a
          Compose file becomes roll apps services with New service → A file.
        </p>
      )}
      {repos.length > 0 && (
        <div className="mt-4 w-full max-w-[520px]">
          <SuggestPreview projectId={projectId} />
        </div>
      )}
      {repos.length > 0 && (
        <button onClick={onBranch} className={`${btn} mt-4`}>
          <GitBranch className="size-3.5" strokeWidth={1.5} />
          Preview a branch
        </button>
      )}
    </div>
  );
}

function BranchForm({
  projectId,
  repos,
  act,
  onDone,
  onCancel,
}: {
  projectId: string;
  repos: string[];
  act: <T>(fn: () => Promise<T>) => Promise<T>;
  onDone: (p: Preview) => void;
  onCancel: () => void;
}) {
  const [repo, setRepo] = useState(repos[0] ?? "");
  const [branch, setBranch] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  return (
    <form
      className="rise mt-4 rounded-xl border border-line-2 bg-panel p-3 inset-shadow-highlight"
      onSubmit={async (e) => {
        e.preventDefault();
        if (!repo || !branch.trim() || busy) return;
        setBusy(true);
        setError(null);
        try {
          onDone(await act(() => previewsApi.create(projectId, repo, { branch: branch.trim() })));
        } catch (err) {
          setError(errorText(err));
        } finally {
          setBusy(false);
        }
      }}
      onKeyDown={(e) => e.key === "Escape" && onCancel()}
    >
      <div className="flex flex-wrap gap-2">
        <select aria-label="Repository" value={repo} onChange={(e) => setRepo(e.target.value)} className={`${field} min-w-0 font-mono max-sm:w-full`}>
          {repos.map((r) => (
            <option key={r} value={r}>
              {r}
            </option>
          ))}
        </select>
        <input
          autoFocus
          aria-label="Branch"
          placeholder="branch"
          value={branch}
          onChange={(e) => setBranch(e.target.value)}
          className={`${field} min-w-[140px] flex-1 font-mono`}
          spellCheck={false}
        />
        <button type="submit" disabled={!repo || !branch.trim() || busy} className="h-8 rounded-lg bg-fg px-3 text-[12.5px] font-medium text-bg transition-opacity hover:opacity-90 disabled:opacity-40">
          {busy ? "Creating…" : "Create preview"}
        </button>
        <button type="button" onClick={onCancel} className="h-8 rounded-lg px-2.5 text-[12.5px] text-muted hover:bg-fg/[0.05] hover:text-fg">
          Cancel
        </button>
      </div>
      <p className="mt-2 text-[11px] text-subtle">It runs until you delete it or its time without a push or visit runs out.</p>
      {error && <p className="mt-2 rounded-lg border border-danger/40 bg-danger/10 px-2.5 py-1.5 text-[12px] text-danger">{error}</p>}
    </form>
  );
}
