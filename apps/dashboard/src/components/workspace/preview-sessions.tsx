import { useEffect, useState } from "react";
import { duration, type Preview, type PreviewSession, previewsApi } from "@/lib/previews-api";
import { Label } from "./inspector";
import { FeedbackForm } from "./preview-feedback";
import { MakeFlow } from "./preview-flows";
import { SessionReplay } from "./preview-replay";
import { errorText, since } from "./previews-common";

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
                  <SessionReplay previewId={p.id} session={s.id} onNote={(at) => setNoting({ session: s, at })} />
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
