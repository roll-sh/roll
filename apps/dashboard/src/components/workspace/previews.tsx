import { GitBranch, MessageSquare, MonitorPlay, Settings2 } from "lucide-react";
import { Suspense, useCallback, useEffect, useMemo, useRef, useState } from "react";
import { SkeletonList } from "../loading";
import { matches, openNotes, type PreviewShow } from "@/lib/preview-filter";
import { openUrl, previewsApi, type Preview, type PreviewSettings, type PreviewUsage } from "@/lib/previews-api";
import type { WorkspaceProject } from "@/lib/workspace-api";
import { resourceKey, type ResourceView } from "@/lib/workspace-resources";
import { Inspector } from "./inspector";
import { KindTile } from "./kind";
import { SuggestPreview } from "./preview-suggest";
import type { PreviewFeedback } from "./preview-feedback";
import { ProjectNotes } from "./preview-notes";
import { ProjectSessions } from "./preview-sessions";
import { errorText, money, usePreviewMark, usePreviews } from "./previews-common";
import { FILTER_FROM, ListFilter, PreviewCard, previewGrid, toReview } from "./preview-rows";
import { Connecting } from "../loading";
import { Link } from "../link";
import { whenOpened } from "../lazy-dialogs";
import { onDemand, useWarm } from "../on-demand";

// A preview's sheet and the project's preview rules open on a click: their code (the sheet's
// replay player, apps' and secrets' clients) loads once the list is up and the browser idle, or
// on first opening, not with the list.
const PreviewSheet = onDemand(() => import("./preview-sheet").then((m) => m.PreviewSheet));
const PreviewSettingsDialog = whenOpened(() => import("./preview-settings").then((m) => m.PreviewSettingsDialog), (p) => p.open);
const SHEET = [PreviewSheet];

const btn =
  "flex h-8 items-center gap-1.5 rounded-lg border border-line-2 bg-raised px-3 text-[13px] font-medium whitespace-nowrap inset-shadow-highlight transition-colors hover:border-line-3 disabled:opacity-50";
const field = "h-9 rounded-lg border border-line-2 bg-canvas px-3 text-[13px] outline-none transition-colors focus:border-accent/60";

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
  const readRules = useCallback(() => {
    setSettingsError(null);
    previewsApi.settings(project.id).then(setSettings, (e) => setSettingsError(errorText(e)));
  }, [project.id]);
  useEffect(readRules, [readRules]);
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
      {/* On a wide screen the list makes room for the open sheet (522 px and its insets), so
          no card hides under it; on a narrow one the sheet covers the list, as a drawer does. */}
      <div className={`absolute inset-0 overflow-y-auto [scrollbar-width:thin] transition-[padding] duration-300 ease-drawer motion-reduce:transition-none ${opened ? "xl:pr-[538px]" : ""}`}>
        <div className="mx-auto w-full max-w-[1180px] px-4 pt-8 pb-16 md:px-6">
          <header className="flex flex-wrap items-start gap-x-4 gap-y-4">
            {/* Room for the summary line: on a narrow screen the buttons go under it, not beside. */}
            <div className="min-w-0 flex-1 basis-[220px]">
              <h1 className="text-[26px] leading-[1.15] font-semibold tracking-[-0.045em]">Previews</h1>
              <Spent usage={usage} />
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
                {noted.open > 0 && <span className={`tabular-nums ${noted.unanswered ? "text-accent" : "text-subtle"}`}>{noted.open}</span>}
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
              <Link href="/dashboard/previews" className={btn}>
                Yours in every project
              </Link>
            </div>
          </header>

          {settingsError && <Unread error={settingsError} again={readRules} className="mt-4" />}
          {settings && !settings.enabled && (
            <div className="rise mt-5 flex flex-wrap items-center gap-3 rounded-xl border border-line-2 bg-raised px-4 py-3 inset-shadow-highlight">
              <p className="min-w-0 flex-1 text-[13px] text-muted">
                Previews are off for {project.name}. Pull requests get none until they're on; you can still preview a branch.
              </p>
              <button onClick={turnOn} className="h-8 rounded-lg bg-fg px-3 text-[13px] font-medium text-bg transition-opacity hover:opacity-90">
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

          {error && !list && <p className="mt-4 rounded-lg border border-danger/40 bg-danger/10 px-3.5 py-2.5 text-[13px] text-danger">Previews didn't load: {error}</p>}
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
              <ul className={previewGrid} aria-label="Previews">
                {/* Those waiting for a visual review first (a stable sort keeps the rest newest first). */}
                {[...shown].sort((a, b) => Number(toReview(b)) - Number(toReview(a))).map((p) => (
                  <PreviewCard key={p.id} preview={p} open={p.id === openId} onOpen={() => setOpenId(p.id)} />
                ))}
              </ul>
            ) : (
              <p className="mt-5 text-[13px] text-subtle">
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
          {listing && !list && !error && <div className="mt-6 text-[13px] text-subtle"><Connecting shape="lines" rows={2} label="Loading…" /></div>}
        </div>
      </div>

      <Inspector peek open={!!opened} onClose={() => setOpenId(null)}>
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
        unread={settingsError && !settings ? <Unread error={settingsError} again={readRules} /> : undefined}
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

/** Why the rules aren't here. */
const Unread = ({ error, again, className = "" }: { error: string; again: () => void; className?: string }) => (
  <div role="alert" className={`flex flex-wrap items-center gap-3 rounded-lg border border-danger/40 bg-danger/10 px-3.5 py-2.5 ${className}`}>
    <p className="min-w-0 flex-1 basis-[220px] text-[13px] text-danger">{error}</p>
    <button type="button" className={btn} onClick={again}>
      Try again
    </button>
  </div>
);

/** What the project's previews cost, and how much of their budget is gone. */
function Spent({ usage: u }: { usage: PreviewUsage | null }) {
  if (!u) return <p className="mt-1.5 h-5" />;
  const max = u.max_usd_month ?? 0;
  const spent = u.spent_usd_month ?? 0;
  return (
    <div data-family="build" className="mt-1.5">
      <p className="text-[13.5px] text-muted" title={`${money(u.sleeping_usd_month)} a month while they sleep, ${money(u.active_usd_hour)} an hour while they all run`}>
        {u.previews} {u.previews === 1 ? "copy" : "copies"} of this project. {max ? `${money(spent)} of the ${money(max)} budget spent this month.` : `${money(u.month_to_date_usd)} this month.`}
      </p>
      {max > 0 && (
        <>
          <div className="spent-meter mt-3 max-w-[360px]" data-thin data-full={spent >= max * 0.8 || undefined} style={{ ["--part" as string]: `${Math.min(100, Math.max(spent > 0 ? 2 : 0, (spent / max) * 100))}%` }}>
            <i />
          </div>
          {(u.budget_asleep_since || spent >= max) && (
            <p className="mt-2 text-[13px] text-danger">{u.budget_asleep_since ? "They stay asleep until the budget is raised or the month ends." : "New previews wait until the budget is raised or the month ends."}</p>
          )}
        </>
      )}
    </div>
  );
}

function Empty({ projectId, repos, onBranch }: { projectId: string; repos: string[]; onBranch: () => void }) {
  return (
    <div className="rise mt-14 grid place-items-center px-4 text-center">
      <KindTile kind="service" size={52} />
      <h2 className="mt-4 text-[20px] font-semibold tracking-[-0.035em]">No previews yet</h2>
      <p className="mt-1.5 max-w-[52ch] text-[13.5px] leading-relaxed text-pretty text-muted">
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
        <p className="mt-2 max-w-[56ch] text-[12.5px] leading-relaxed text-pretty text-subtle">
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
      className="rise mt-5 rounded-xl border border-line-2 bg-raised p-4 inset-shadow-highlight"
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
        <button type="submit" disabled={!repo || !branch.trim() || busy} className="h-9 rounded-lg bg-fg px-3.5 text-[13px] font-medium text-bg transition-opacity hover:opacity-90 disabled:opacity-40">
          {busy ? "Creating…" : "Create preview"}
        </button>
        <button type="button" onClick={onCancel} className="h-9 rounded-lg px-3 text-[13px] text-muted hover:bg-fg/[0.05] hover:text-fg">
          Cancel
        </button>
      </div>
      <p className="mt-2.5 text-[12.5px] text-subtle">It runs until you delete it or its time without a push or visit runs out.</p>
      {error && <p className="mt-2 rounded-lg border border-danger/40 bg-danger/10 px-3 py-2 text-[13px] text-danger">{error}</p>}
    </form>
  );
}
