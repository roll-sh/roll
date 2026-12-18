import { ExternalLink } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { counts, matches, openNotes, SHOW_LABEL, type PreviewShow } from "@/lib/preview-filter";
import { checkSummary, openUrl, previewsApi, screenshotUrl, type Preview } from "@/lib/previews-api";
import { host, money, previewOf, since, STATE_LABEL, StateDot } from "./previews-common";

// A preview's row and a list's filter: a project's Previews tab and "Your previews" across projects.

/** The list's filter shows once a project has this many previews. */
export const FILTER_FROM = 4;

/** Search and state for a long list (Vercel's deployments list): every word matches a title,
 * branch, slug, repo or `#number`; the states show their counts. */
export function ListFilter({ list, text, show, onText, onShow }: { list: Preview[]; text: string; show: PreviewShow; onText: (t: string) => void; onShow: (s: PreviewShow) => void }) {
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
export const toReview = (p: Preview) => p.visual_review?.state === "changed" && p.desired !== "deleted";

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

/** Why it waits on the reader (`GET /v1/previews?for=me`'s rows): its sign-off asked of them, a
 * review roll code asks of them, notes assigned to them, notes that mention them. Quiet: the list they're in says they wait. */
function WaitingOn({ preview: p }: { preview: Preview }) {
  const w = p.waiting;
  if (!w) return null;
  const tag = "shrink-0 rounded border border-line-2 px-1 text-[10.5px] text-soft";
  return (
    <>
      {w.sign_off && (
        <span className={tag} title="Its preview asks you to sign off on it at its latest push">
          sign-off asked
        </span>
      )}
      {w.review && (
        <span className={tag} title="Its change asks you for a review of its latest push">
          review asked
        </span>
      )}
      {w.assigned > 0 && (
        <span className={tag} title={`${w.assigned} open ${w.assigned === 1 ? "note is" : "notes are"} assigned to you`}>
          <span className="font-mono tabular-nums">{w.assigned}</span> assigned
        </span>
      )}
      {w.mentions > 0 && (
        <span className={tag} title={`${w.mentions} open ${w.mentions === 1 ? "note mentions" : "notes mention"} you and you haven't answered`}>
          <span className="font-mono tabular-nums">{w.mentions}</span> {w.mentions === 1 ? "mention" : "mentions"}
        </span>
      )}
    </>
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

/** A preview's row in a list: its state, title, what it's of, what waits on it, its services' links
 * and its cost. `project`: the project's name, on a list across projects. */
export function PreviewRow({ preview: p, open, onOpen, project }: { preview: Preview; open: boolean; onOpen: () => void; project?: string }) {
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
          <WaitingOn preview={p} />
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
          {project && <span title={`In ${project}`} className="min-w-0 shrink-0 truncate text-[11px] text-muted max-w-[160px]">{project}</span>}
          <span title={p.repo} className="min-w-0 truncate font-mono text-[11px] text-subtle max-sm:hidden">{p.repo}</span>
          <span className="ml-auto shrink-0 text-[11px] text-subtle" title={new Date(p.last_active_at).toLocaleString()}>
            {p.state === "ready" || p.state === "sleeping" ? `${STATE_LABEL[p.state]} · ${since(p.last_active_at)}` : STATE_LABEL[p.state]}
          </span>
          {p.screenshot_at ? <Thumb id={p.id} at={p.screenshot_at} /> : null}
        </div>
        <div className="mt-1.5 flex flex-wrap items-center gap-x-3 gap-y-1 pl-3.5">
          {p.services.map((s) =>
            s.worker ? (
              <span key={s.name} className="flex min-h-6 min-w-0 items-center gap-1 font-mono text-[11px] text-muted">
                {s.name}
                <span className="text-subtle">worker</span>
              </span>
            ) : (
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
            ),
          )}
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
