import { X } from "lucide-react";
import { useEffect, useMemo, useRef, useState } from "react";
import { duration, type Preview, type PreviewSession, type ProjectSession, previewsApi, type SessionFilter, stepParam } from "@/lib/previews-api";
import { Connecting } from "../ui";
import { Label } from "./inspector";
import { FeedbackForm } from "./preview-feedback";
import { MakeFlow } from "./preview-flows";
import { SessionReplay } from "./preview-replay";
import { errorText, previewOf, since } from "./previews-common";

const WHY: Record<PreviewSession["why"][number], string> = { error: "error", request: "failed request", rage: "rage click" };

/** Why a session was kept, as a person reads it: what went wrong, or that it's a sample. */
export function whyWords(why: PreviewSession["why"]): string {
  return why.length ? why.map((w) => WHY[w] ?? w).join(", ") : "sample";
}

/**
 * The team's sessions kept without a note (docs/previews.md, "Sessions kept without a note";
 * LogRocket's and PostHog's session lists): who, the page, what went wrong and when, newest first.
 * Each opens the note's player; "Note this moment" there opens the note's form at the moment shown,
 * which posts the note as a page's button does and keeps the session's replay up to then with it.
 * Nothing when the project keeps none and has none.
 */
export function Sessions({ preview: p }: { preview: Preview }) {
  const [data, setData] = useState<{ sessions: PreviewSession[]; on: boolean; days: number } | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [open, setOpen] = useState<string | null>(null);
  const [noting, setNoting] = useState<{ session: PreviewSession; at: number } | null>(null);
  useEffect(() => {
    let live = true;
    previewsApi.sessions(p.id).then(
      (d) => live && (setData(d), setError(null)),
      (e: unknown) => live && setError(errorText(e)),
    );
    return () => {
      live = false;
    };
  }, [p.id, p.updated_at]);
  if (error || !data || (!data.on && data.sessions.length === 0)) return null;
  return (
    <section>
      <Label>Sessions</Label>
      {data.sessions.length === 0 ? (
        <p className="text-[11.5px] text-subtle">
          None kept yet. A team member&apos;s visit is kept when something goes wrong on it (an error, a failed request, a rage click), for {data.days}{" "}
          {data.days === 1 ? "day" : "days"}.
        </p>
      ) : (
        <ul className="space-y-1">
          {data.sessions.map((s) => (
            <li key={s.id} className="text-[12px]">
              <button
                type="button"
                aria-expanded={open === s.id}
                onClick={() => {
                  setOpen(open === s.id ? null : s.id);
                  setNoting(null);
                }}
                className="flex w-full items-baseline gap-2.5 rounded-md px-1.5 py-1 text-left transition-colors hover:bg-fg/[0.04]"
              >
                <span className="w-14 shrink-0 text-right font-mono text-[10.5px] text-subtle" title={new Date(s.at).toLocaleString()}>
                  {since(s.at)}
                </span>
                <span className="min-w-0 flex-1 truncate">
                  <span className="font-mono text-soft">{s.by}</span> <span className="font-mono text-[11px] text-muted">{s.path || "/"}</span>
                </span>
                <span className={`shrink-0 text-[11px] ${s.why.length ? "text-danger" : "text-subtle"}`}>{whyWords(s.why)}</span>
                <span className="w-10 shrink-0 text-right font-mono text-[10.5px] text-subtle tabular-nums">{duration(s.ms)}</span>
              </button>
              {open === s.id && (
                <div className="px-1.5 pb-2">
                  <SessionReplay previewId={p.id} session={s.id} link={s.link} onNote={(at) => setNoting({ session: s, at })} />
                  {!s.outside && <MakeFlow projectId={p.project} from={{ preview: p.id, session: s.id }} />}
                  {noting?.session.id === s.id && (
                    <div className="mt-2">
                      <FeedbackForm key={noting.at} preview={p} feedback={{ path: s.path, selector: "", note: "", session: { id: s.id, at: noting.at } }} />
                    </div>
                  )}
                </div>
              )}
            </li>
          ))}
        </ul>
      )}
    </section>
  );
}

/** Sessions a page of the project's list holds. */
const PAGE = 50;

/** How far back the list's time filter reaches (ms; none: the project's days). */
const WHEN: { label: string; ms: number | null }[] = [
  { label: "Any time", ms: null },
  { label: "Last hour", ms: 3_600_000 },
  { label: "Last 24 hours", ms: 86_400_000 },
  { label: "Last 3 days", ms: 3 * 86_400_000 },
  { label: "Last 7 days", ms: 7 * 86_400_000 },
];

const WHY_FILTER: { value: NonNullable<SessionFilter["why"]> | ""; label: string }[] = [
  { value: "", label: "Any reason" },
  { value: "error", label: "Errors" },
  { value: "request", label: "Failed requests" },
  { value: "rage", label: "Rage clicks" },
  { value: "sample", label: "Samples" },
];

const select =
  "h-7 min-w-0 rounded-md border border-line-2 bg-raised px-1.5 text-[12px] text-soft outline-none transition-colors hover:border-line-3 focus-visible:border-accent";

/** A step of what a person did, as the filter is being written: what kind, and its selector, path or status. */
type StepDraft = { kind: "" | "click" | "visit" | "error" | "status"; value: string };

const STEP_KINDS: { value: StepDraft["kind"]; label: string; placeholder?: string }[] = [
  { value: "click", label: "Clicked", placeholder: "#pay" },
  { value: "visit", label: "Visited", placeholder: "/checkout" },
  { value: "error", label: "Hit an error" },
  { value: "status", label: "Got a status ≥", placeholder: "500" },
];

/** A step's `did`/`then` once it says something whole, else nothing. */
export function stepOf(d: StepDraft): string | undefined {
  const v = d.value.trim();
  switch (d.kind) {
    case "error":
      return stepParam({ kind: "error" });
    case "click":
      return v ? stepParam({ kind: "click", sel: v }) : undefined;
    case "visit":
      return v ? stepParam({ kind: "visit", path: v.startsWith("/") ? v : `/${v}` }) : undefined;
    case "status": {
      const n = Number(v);
      return Number.isInteger(n) && n >= 100 && n <= 599 ? stepParam({ kind: "status", n }) : undefined;
    }
    default:
      return undefined;
  }
}

/** One step of the "did" filter: its kind, and what it names (none for an error). */
function StepPicker({ label, empty, draft, onChange }: { label: string; empty: string; draft: StepDraft; onChange: (d: StepDraft) => void }) {
  const kind = STEP_KINDS.find((k) => k.value === draft.kind);
  return (
    <span className="flex items-center gap-1">
      <select aria-label={label} value={draft.kind} onChange={(e) => onChange({ kind: e.target.value as StepDraft["kind"], value: e.target.value === "status" ? "500" : "" })} className={select}>
        <option value="">{empty}</option>
        {STEP_KINDS.map((k) => (
          <option key={k.value} value={k.value}>
            {k.label}
          </option>
        ))}
      </select>
      {kind?.placeholder && (
        <input
          value={draft.value}
          onChange={(e) => onChange({ ...draft, value: e.target.value })}
          maxLength={draft.kind === "status" ? 3 : 200}
          inputMode={draft.kind === "status" ? "numeric" : undefined}
          placeholder={kind.placeholder}
          aria-label={`${label}: ${kind.label.toLowerCase()}`}
          className={`${select} ${draft.kind === "status" ? "w-14" : "w-32"} px-2 font-mono`}
        />
      )}
    </span>
  );
}

/** A session a link opened (`?session=…&of=…&at=…`): its player at the link's moment, above the
 * list. Only someone who reads the preview's notes sees it; anyone else is told it isn't theirs. */
function LinkedSession({ linked, previews, onClose }: { linked: { session: string; of: string; at?: number }; previews: Preview[]; onClose: () => void }) {
  const [meta, setMeta] = useState<PreviewSession | null>(null);
  useEffect(() => {
    let live = true;
    previewsApi.sessions(linked.of).then(
      (d) => live && setMeta(d.sessions.find((s) => s.id === linked.session) ?? null),
      () => {},
    );
    return () => {
      live = false;
    };
  }, [linked.of, linked.session]);
  const p = previews.find((x) => x.id === linked.of);
  return (
    <section aria-label="Linked session" className="rise mt-4 rounded-xl border border-line-2 bg-panel px-3 py-2.5 inset-shadow-highlight">
      <div className="flex items-center gap-2 text-[13px]">
        <span className="min-w-0 truncate">
          {meta ? (
            <>
              <span className="font-medium text-soft">{meta.by}</span> <span className="font-mono text-[11.5px] text-muted">{meta.path || "/"}</span>{" "}
              <span className={`text-[11.5px] ${meta.why.length ? "text-danger" : "text-subtle"}`}>{whyWords(meta.why)}</span>
            </>
          ) : (
            <span className="text-soft">A linked session</span>
          )}
        </span>
        {p && <span className="shrink-0 font-mono text-[11px] text-subtle">{previewOf(p)}</span>}
        <button type="button" onClick={onClose} aria-label="Close the linked session" className="ml-auto grid size-6 shrink-0 place-items-center rounded-md text-subtle transition-colors hover:bg-fg/[0.05] hover:text-fg">
          <X className="size-3.5" strokeWidth={1.5} />
        </button>
      </div>
      <SessionReplay previewId={linked.of} session={linked.session} at={linked.at} link={meta?.link} />
    </section>
  );
}

/**
 * The project's kept sessions in one list (LogRocket's and PostHog's session lists): every
 * preview's the person reads, newest first, filtered by person, why, preview or branch, page and
 * time, and searched in the page and its errors' words. Each row says who, where, what went wrong
 * (the first error's words) and how much its timeline holds; it opens the player in place, with
 * its errors and requests beside it. `onOpen` opens the session's preview.
 */
export function ProjectSessions({
  projectId,
  previews,
  onOpen,
  linked,
  onCloseLinked,
}: {
  projectId: string;
  previews: Preview[];
  onOpen: (preview: string) => void;
  /** A session a link names, opened at its moment above the list. */
  linked?: { session: string; of: string; at?: number };
  onCloseLinked?: () => void;
}) {
  const [words, setWords] = useState("");
  const [q, setQ] = useState("");
  const [by, setBy] = useState("");
  const [why, setWhy] = useState<SessionFilter["why"] | "">("");
  const [where, setWhere] = useState("");
  const [path, setPath] = useState("");
  const [when, setWhen] = useState(0);
  const [didDraft, setDidDraft] = useState<StepDraft>({ kind: "", value: "" });
  const [thenDraft, setThenDraft] = useState<StepDraft>({ kind: "", value: "" });
  const [steps, setSteps] = useState<{ did?: string; then?: string }>({});
  const [data, setData] = useState<{ sessions: ProjectSession[]; next: string | null; people: string[]; on: boolean; days: number } | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [more, setMore] = useState(false);
  const [open, setOpen] = useState<string | null>(null);
  // The read the list now shows: a slower, older one is dropped.
  const turn = useRef(0);

  // Typing searches once it pauses.
  useEffect(() => {
    const t = setTimeout(() => setQ(words.trim()), 300);
    return () => clearTimeout(t);
  }, [words]);
  // And filters by what was done (`then` only after a `did`).
  useEffect(() => {
    const t = setTimeout(() => {
      const did = stepOf(didDraft);
      const then = did ? stepOf(thenDraft) : undefined;
      setSteps((s) => (s.did === did && s.then === then ? s : { did, then }));
    }, 300);
    return () => clearTimeout(t);
  }, [didDraft, thenDraft]);

  const filter = useMemo((): SessionFilter => {
    const back = WHEN[when]?.ms;
    return {
      q: q || undefined,
      by: by || undefined,
      why: why || undefined,
      path: path || undefined,
      preview: where.startsWith("pv:") ? where.slice(3) : undefined,
      branch: where.startsWith("br:") ? where.slice(3) : undefined,
      since: back ? Date.now() - back : undefined,
      did: steps.did,
      then: steps.then,
    };
  }, [q, by, why, path, where, when, steps]);

  useEffect(() => {
    const mine = ++turn.current;
    previewsApi.projectSessions(projectId, { ...filter, limit: PAGE }).then(
      (page) => {
        if (mine !== turn.current) return;
        setData(page);
        setError(null);
      },
      (e: unknown) => mine === turn.current && setError(errorText(e)),
    );
  }, [projectId, filter]);

  const loadMore = async () => {
    if (!data?.next) return;
    const mine = turn.current;
    setMore(true);
    try {
      const page = await previewsApi.projectSessions(projectId, { ...filter, limit: PAGE, after: data.next });
      if (mine !== turn.current) return;
      setData((d) => (d ? { ...page, sessions: [...d.sessions, ...page.sessions] } : page));
    } catch (e) {
      setError(errorText(e));
    } finally {
      setMore(false);
    }
  };

  const branches = [...new Set(previews.map((p) => p.branch).filter((b): b is string => !!b))];
  const filtered = !!(q || by || why || path || where || when || steps.did);
  return (
    <section aria-label="Sessions" className="rise">
      {linked && <LinkedSession key={`${linked.of}:${linked.session}:${linked.at ?? ""}`} linked={linked} previews={previews} onClose={() => onCloseLinked?.()} />}
      <div className="mt-4 flex flex-wrap items-center gap-1.5" role="group" aria-label="Filter sessions">
        <input
          type="search"
          value={words}
          onChange={(e) => setWords(e.target.value)}
          maxLength={200}
          placeholder="Search errors, pages, requests"
          aria-label="Search the sessions' errors, pages and requests"
          className={`${select} w-56 px-2`}
        />
        <select aria-label="Person" value={by} onChange={(e) => setBy(e.target.value)} className={select}>
          <option value="">Anyone</option>
          {(data?.people ?? []).map((p) => (
            <option key={p} value={p}>
              {p}
            </option>
          ))}
        </select>
        <select aria-label="Why it was kept" value={why} onChange={(e) => setWhy(e.target.value as SessionFilter["why"] | "")} className={select}>
          {WHY_FILTER.map((w) => (
            <option key={w.value} value={w.value}>
              {w.label}
            </option>
          ))}
        </select>
        <select aria-label="Preview or branch" value={where} onChange={(e) => setWhere(e.target.value)} className={`${select} max-w-56`}>
          <option value="">Every preview</option>
          {branches.map((b) => (
            <option key={`br:${b}`} value={`br:${b}`}>
              Branch {b}
            </option>
          ))}
          {previews.map((p) => (
            <option key={p.id} value={`pv:${p.id}`}>
              {previewOf(p)} {p.title}
            </option>
          ))}
        </select>
        <select aria-label="When" value={when} onChange={(e) => setWhen(Number(e.target.value))} className={select}>
          {WHEN.map((w, i) => (
            <option key={w.label} value={i}>
              {w.label}
            </option>
          ))}
        </select>
        <StepPicker label="What they did" empty="Did anything" draft={didDraft} onChange={setDidDraft} />
        {stepOf(didDraft) && <StepPicker label="Then" empty="then anything" draft={thenDraft} onChange={setThenDraft} />}
        {path && (
          <button
            type="button"
            onClick={() => setPath("")}
            aria-label={`Any page, not only ${path}`}
            className="flex h-7 items-center gap-1 rounded-md border border-line-3 bg-fg/[0.07] px-2 font-mono text-[11px] text-fg"
          >
            {path} <X className="size-3.5" strokeWidth={1.5} aria-hidden="true" />
          </button>
        )}
      </div>
      {error && (
        <p role="alert" className="mt-3 rounded-lg border border-danger/40 bg-danger/10 px-3 py-2 text-[12px] text-danger">
          Sessions didn&apos;t load: {error}
        </p>
      )}
      {!data && !error && (
        <div className="mt-6 text-[12.5px] text-subtle">
          <Connecting shape="lines" rows={2} label="Loading…" />
        </div>
      )}
      {data && !error && data.sessions.length === 0 && (
        <p className="mt-4 text-[12.5px] text-subtle">
          {filtered
            ? "No kept session matches."
            : data.on
              ? `None kept yet. A team member's visit is kept when something goes wrong on it (an error, a failed request, a rage click), for ${data.days} ${data.days === 1 ? "day" : "days"}.`
              : "This project keeps no sessions. Turn them on in its rules (Sessions) to keep a team member's visit when something goes wrong on it."}
        </p>
      )}
      {data && data.sessions.length > 0 && (
        <ul className="mt-3 overflow-hidden rounded-xl border border-line-2 bg-panel inset-shadow-highlight" aria-label="Kept sessions">
          {data.sessions.map((s) => (
            <SessionRow
              key={`${s.preview}:${s.id}`}
              session={s}
              open={open === `${s.preview}:${s.id}`}
              onToggle={() => setOpen(open === `${s.preview}:${s.id}` ? null : `${s.preview}:${s.id}`)}
              onPath={() => setPath(s.path)}
              onPreview={() => onOpen(s.preview)}
            />
          ))}
        </ul>
      )}
      {data?.next && (
        <button
          onClick={() => void loadMore()}
          disabled={more}
          className="mt-3 h-7 rounded-md border border-line-2 bg-raised px-2.5 text-[12px] font-medium inset-shadow-highlight transition-colors hover:border-line-3 disabled:opacity-50"
        >
          {more ? "Loading…" : "Show older sessions"}
        </button>
      )}
    </section>
  );
}

function SessionRow({ session: s, open, onToggle, onPath, onPreview }: { session: ProjectSession; open: boolean; onToggle: () => void; onPath: () => void; onPreview: () => void }) {
  const holds = [
    s.errors && `${s.errors} ${s.errors === 1 ? "error" : "errors"}`,
    s.console && `${s.console} console ${s.console === 1 ? "line" : "lines"}`,
    s.requests && `${s.requests} ${s.requests === 1 ? "request" : "requests"}`,
  ]
    .filter(Boolean)
    .join(", ");
  return (
    <li className={`border-t border-line first:border-t-0 transition-colors ${open ? "bg-fg/[0.03]" : "hover:bg-fg/[0.03]"}`}>
      <button
        type="button"
        onClick={onToggle}
        aria-expanded={open}
        aria-label={`${s.by} on ${s.path || "/"}, ${whyWords(s.why)}${s.error ? `: ${s.error}` : ""}`}
        className="block w-full px-3 py-2.5 text-left outline-none focus-visible:outline-2 focus-visible:outline-solid focus-visible:-outline-offset-2 focus-visible:outline-accent"
      >
        <div className="flex items-center gap-2 text-[13px]">
          <span className="shrink-0 font-medium text-soft">{s.by}</span>
          <span className="min-w-0 truncate font-mono text-[11.5px] text-muted">{s.path || "/"}</span>
          <span className={`shrink-0 text-[11.5px] ${s.why.length ? "text-danger" : "text-subtle"}`}>{whyWords(s.why)}</span>
          {s.outside && (
            <span className="shrink-0 rounded border border-line-2 px-1 text-[10.5px] text-muted" title="On a fork's preview: its page's words are from outside the team, shown as text only">
              outside the team
            </span>
          )}
          <span className="ml-auto shrink-0 text-[11px] text-subtle" title={new Date(s.at).toLocaleString()}>
            {since(s.at)}
          </span>
        </div>
        {s.error && (
          <p title={s.error} className="mt-1 truncate font-mono text-[11px] text-danger">
            {s.error}
          </p>
        )}
        <div className="mt-1 flex flex-wrap items-center gap-x-2 gap-y-0.5 text-[11.5px] text-muted">
          {/* main's preview is titled by its branch: said once. */}
          {s.title !== previewOf(s) && (
            <span title={s.title} className="min-w-0 truncate">
              {s.title}
            </span>
          )}
          <span className="shrink-0 font-mono text-[11px] text-subtle">{previewOf(s)}</span>
          {holds && <span className="shrink-0 text-subtle">{holds}</span>}
          <span className="shrink-0 font-mono text-[11px] text-subtle tabular-nums">{duration(s.ms)}</span>
        </div>
      </button>
      {open && (
        <div className="px-3 pb-3">
          <div className="flex flex-wrap gap-1.5">
            <button type="button" onClick={onPath} className="h-6 rounded-md border border-line-2 px-2 text-[11px] text-soft transition-colors hover:bg-fg/[0.05] hover:text-fg">
              Only this page
            </button>
            <button type="button" onClick={onPreview} className="h-6 rounded-md border border-line-2 px-2 text-[11px] text-soft transition-colors hover:bg-fg/[0.05] hover:text-fg">
              Open its preview
            </button>
          </div>
          <SessionReplay previewId={s.preview} session={s.id} link={s.link} />
        </div>
      )}
    </li>
  );
}
