import "./previews.css";
import { ArrowUpRight, Search } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { counts, openNotes, SHOW_LABEL, type PreviewShow } from "@/lib/preview-filter";
import { checkSummary, openUrl, previewsApi, screenshotUrl, type Preview, type PreviewState } from "@/lib/previews-api";
import { host, money, previewOf, since, STATE_LABEL, StateDot } from "./previews-common";

// A preview's card and a list's filter: a project's Previews tab and "Your previews" across projects.

/** The list's filter shows once a project has this many previews. */
export const FILTER_FROM = 4;

/** Search and state for a long list (Vercel's deployments list): every word matches a title,
 * branch, slug, repo or `#number`; the states show their counts. */
export function ListFilter({ list, text, show, onText, onShow }: { list: Preview[]; text: string; show: PreviewShow; onText: (t: string) => void; onShow: (s: PreviewShow) => void }) {
  const n = counts(list);
  return (
    <div className="mt-6 flex flex-wrap items-center gap-2">
      <label className="flex h-9 w-[min(280px,100%)] items-center gap-2 rounded-lg border border-line-2 bg-raised px-3 text-subtle transition-colors focus-within:border-accent/60">
        <Search className="size-4 shrink-0" strokeWidth={1.5} />
        <input
          value={text}
          onChange={(e) => onText(e.target.value)}
          placeholder="Find by title, branch or number"
          aria-label="Filter previews"
          className="min-w-0 flex-1 bg-transparent text-[13px] text-fg outline-none placeholder:text-subtle"
        />
      </label>
      <div className="flex flex-wrap items-center gap-1.5" role="group" aria-label="Show">
        {(Object.keys(SHOW_LABEL) as PreviewShow[])
          .filter((s) => s === "all" || n[s] > 0)
          .map((s) => (
            <button
              key={s}
              onClick={() => onShow(s)}
              aria-pressed={show === s}
              className={`flex h-8 items-center gap-1.5 rounded-full border px-3 text-[12.5px] transition-colors ${show === s ? "border-line-3 bg-fg/[0.08] font-medium text-fg" : "border-line-2 text-muted hover:border-line-3 hover:text-fg"}`}
            >
              {SHOW_LABEL[s]} <span className="font-normal text-subtle tabular-nums">{n[s]}</span>
            </button>
          ))}
      </div>
    </div>
  );
}

/** The cards' grid: as many across as fit. */
export const previewGrid = "mt-5 grid grid-cols-[repeat(auto-fill,minmax(min(280px,100%),1fr))] gap-4";

/** A card's short facts, quiet unless one asks for somebody. */
const tag = (tone: "plain" | "accent" | "danger" = "plain") =>
  `inline-flex h-6 shrink-0 items-center gap-1 rounded-full px-2.5 text-[12px] tabular-nums ${tone === "accent" ? "bg-accent/12 text-accent" : tone === "danger" ? "bg-danger/12 text-danger" : "bg-fg/[0.06] text-soft"}`;

/** Its pages differ from main's and nobody has accepted them yet (the `roll/visual` review). */
export const toReview = (p: Preview) => p.visual_review?.state === "changed" && p.desired !== "deleted";

/** What the change's first page added against main (errors, broken links, accessibility and SEO
 * problems), so a list of previews can be scanned without opening each. */
function NewAgainstMain({ preview: p }: { preview: Preview }) {
  const { added } = checkSummary(p);
  if (!added || !p.base_change) return null;
  return (
    <span className={tag("danger")} title={`Its first page has ${added} ${added === 1 ? "problem" : "problems"} ${p.base_change.branch}'s doesn't: open it for which`}>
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
      className={tag(unanswered ? "accent" : "plain")}
      title={`${open} open ${open === 1 ? "note" : "notes"} on its pages${unanswered ? `, ${unanswered} nobody has answered` : ""}: Notes lists them`}
    >
      {open > 99 ? "99+" : open} {open === 1 ? "note" : "notes"}
    </span>
  );
}

/** Why it waits on the reader (`GET /v1/previews?for=me`'s rows): its sign-off asked of them, a
 * review roll code asks of them, notes assigned to them, notes that mention them. Quiet: the list they're in says they wait. */
function WaitingOn({ preview: p }: { preview: Preview }) {
  const w = p.waiting;
  if (!w) return null;
  return (
    <>
      {w.sign_off && (
        <span className={tag()} title="Its preview asks you to sign off on it at its latest push">
          sign-off asked
        </span>
      )}
      {w.review && (
        <span className={tag()} title="Its change asks you for a review of its latest push">
          review asked
        </span>
      )}
      {w.assigned > 0 && (
        <span className={tag()} title={`${w.assigned} open ${w.assigned === 1 ? "note is" : "notes are"} assigned to you`}>
          {w.assigned} assigned
        </span>
      )}
      {w.mentions > 0 && (
        <span className={tag()} title={`${w.mentions} open ${w.mentions === 1 ? "note mentions" : "notes mention"} you and you haven't answered`}>
          {w.mentions} {w.mentions === 1 ? "mention" : "mentions"}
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
        <span className={tag("danger")} title={`${count} ${count === 1 ? "error" : "errors"} in its output in the last hour: open it for which`}>
          {count > 999 ? "999+" : count} {count === 1 ? "error" : "errors"}
        </span>
      )}
    </span>
  );
}

/** A preview in a list: its page as it looks, its state and title, what it's of, what waits on it and
 * its services' links. `project`: the project's name, on a list across projects. */
export function PreviewCard({ preview: p, open, onOpen, project }: { preview: Preview; open: boolean; onOpen: () => void; project?: string }) {
  const what = previewOf(p);
  const up = p.state === "ready" || p.state === "sleeping";
  return (
    <li
      data-family="build"
      className={`group relative flex min-w-0 flex-col overflow-hidden rounded-xl border bg-raised inset-shadow-highlight transition-colors ${open ? "border-[color-mix(in_oklab,var(--family)_60%,transparent)]" : "border-line-2 hover:border-line-3"}`}
    >
      <button
        onClick={onOpen}
        aria-label={`${p.title}: ${STATE_LABEL[p.state]}`}
        className="absolute inset-0 z-10 rounded-xl outline-none focus-visible:outline-2 focus-visible:outline-solid focus-visible:-outline-offset-2 focus-visible:outline-accent"
      />
      <Shot preview={p} />
      <div className="flex flex-1 flex-col p-4">
        <p className="flex items-center gap-2 text-[12.5px] text-muted" title={up ? `Last used ${new Date(p.last_active_at).toLocaleString()}` : undefined}>
          <StateDot state={p.state} />
          <span>{STATE_LABEL[p.state]}</span>
          {up && <span className="ml-auto text-subtle">{since(p.last_active_at)}</span>}
        </p>
        <p title={p.title} className="mt-2 line-clamp-2 text-[15px] leading-snug font-medium tracking-[-0.015em] text-pretty text-fg">
          {p.title}
        </p>
        <p className="mt-1 flex min-w-0 gap-1.5 text-[12.5px] text-subtle">
          {what && <span className="max-w-[60%] shrink-0 truncate text-muted">{what}</span>}
          {project && (
            <span title={`In ${project}`} className="max-w-[50%] shrink-0 truncate text-muted">
              {project}
            </span>
          )}
          <span title={p.repo} className="min-w-0 truncate">
            {p.repo}
          </span>
        </p>
        <div className="mt-3 flex flex-wrap gap-1.5 empty:hidden">
          {toReview(p) && (
            <span className={tag("accent")} title={`Differs from ${p.visual_review?.branch} by ${Math.max(p.visual_review?.percent ?? 0, 0.1).toFixed(1)}%: waiting for a visual review`}>
              to review
            </span>
          )}
          <WaitingOn preview={p} />
          <NewAgainstMain preview={p} />
          <OpenNotes preview={p} />
          <RecentErrors preview={p} />
          {p.reported_by && (
            <span className={tag()} title={`${p.reported_by} reports this pull request (its roll/preview status and comment); this preview says nothing there`}>
              quiet
            </span>
          )}
          {p.baseline && (
            <span className={tag()} title="roll keeps it to compare the project's pull requests with">
              baseline
            </span>
          )}
        </div>
        <div className="mt-auto flex flex-wrap items-center gap-1.5 pt-4">
          {p.services.map((s) =>
            s.worker ? (
              <span key={s.name} className="flex h-7 min-w-0 items-center gap-1.5 px-1 text-[12.5px] text-muted">
                <span className="truncate">{s.name}</span>
                <span className="text-subtle">worker</span>
              </span>
            ) : (
              <a
                key={s.name}
                href={openUrl(s)}
                target="_blank"
                rel="noreferrer"
                title={host(s.url)}
                className="relative z-20 flex h-7 max-w-full min-w-0 items-center gap-1 rounded-md border border-line-2 bg-panel-2 pr-1.5 pl-2.5 text-[12.5px] font-medium text-soft transition-colors hover:border-line-3 hover:text-fg"
                aria-label={`Open ${s.name}`}
              >
                <span className="truncate">{s.name}</span>
                <ArrowUpRight className="size-3.5 shrink-0 text-subtle" strokeWidth={1.75} />
              </a>
            ),
          )}
          {!p.services.length && <span className="text-[12.5px] text-subtle">{p.no_services ? `No services: ${p.no_services.why.replace(/^no services: /, "")}` : "No services"}</span>}
          <span className="ml-auto text-[12.5px] text-subtle tabular-nums" title={`${money(p.cost.sleeping_usd_month)} a month asleep, ${money(p.cost.active_usd_hour)} an hour while it runs`}>
            {money(p.cost.month_to_date_usd)}
          </span>
        </div>
      </div>
    </li>
  );
}

/** What stands where the page isn't: what's happening to it. */
const NO_SHOT: Partial<Record<PreviewState, string>> = {
  queued: "Waiting its turn",
  awaiting_approval: "Someone has to approve this one first",
  creating: "Making it",
  updating: "Updating it",
  deleting: "Deleting it",
};

/** The first service's page (the preview's screenshot), or a board of dots until there is one. */
function Shot({ preview: p }: { preview: Preview }) {
  const [src, setSrc] = useState<string | null>(null);
  const { id, screenshot_at: at } = p;
  useEffect(() => {
    if (!at) return setSrc(null);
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
  const busy = p.state === "creating" || p.state === "updating";
  return (
    <div className="preview-shot relative grid aspect-[16/9] place-items-center overflow-hidden border-b border-line bg-canvas" data-busy={busy || undefined} data-failed={p.state === "failed" || undefined} data-page={(src && p.state !== "failed") || undefined}>
      {src && p.state !== "failed" ? (
        <img src={src} alt="" className={`absolute inset-0 size-full object-cover object-top transition-opacity duration-300 ${p.state === "sleeping" ? "opacity-55 group-hover:opacity-100" : ""}`} />
      ) : p.error ? (
        <p title={p.error} className="relative line-clamp-4 max-w-[34ch] px-5 text-center text-[13px] leading-snug text-pretty text-danger">
          {p.error}
        </p>
      ) : (
        NO_SHOT[p.state] && (
          <p className="relative px-6 text-[13px] text-muted">
            <span className={busy ? "shimmer" : ""}>{NO_SHOT[p.state]}</span>
          </p>
        )
      )}
    </div>
  );
}
