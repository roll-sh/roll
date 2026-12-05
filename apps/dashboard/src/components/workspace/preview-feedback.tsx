import { HorizonMark } from "@roll/brand";
import { MessageSquare } from "lucide-react";
import { useEffect, useState } from "react";
import { codeApi } from "@/lib/code-api";
import { noteDraft, previewsApi, type NoteDraft, type Preview } from "@/lib/previews-api";
import { MentionTextarea } from "./preview-mentions";
import { errorText } from "./previews-common";

/** A note from the preview page's feedback button (docs/previews.md): what it pins and where. */
export interface PreviewFeedback {
  path: string;
  selector: string;
  box?: string;
  viewport?: string;
  note: string;
  /** What went wrong on the page (its uncaught errors, requests answered 400 or more), sent with
   * the note only if the person keeps it. */
  errors?: string[];
  requests?: string[];
  /** What the reviewer did before the note, oldest first (`12s before · click button.pay`): no
   * value they typed. */
  steps?: string[];
  /** The browser it was left in (`Chrome 131 on macOS`). */
  browser?: string;
  /** The picture the reviewer took of their own tab, waiting on the preview for this note (its
   * token, `rsc_…`). */
  screen?: string;
  /** Their own requests through roll before the note, waiting on the preview for it (their
   * token, `rrq_…`): the lines themselves stay on roll. */
  through?: string;
  /** Their session replay before the note, waiting on the preview for it (its token, `rrc_…`):
   * the recording itself stays on roll. */
  recording?: string;
  /** The draft it was read from, waiting on the preview (its token, `rdr_…`): posted, the note
   * claims it, and the page that kept the reviewer's text lets go of it. */
  draft?: string;
  /** A kept session and the moment in it (its clock, ms) the note is left at ("Note this moment"
   * on the sheet's Sessions): posted, its replay up to then becomes the note's. */
  session?: { id: string; at: number };
}

/** The page's own words, kept to one inert line each. */
function lines(v: unknown, most = 5): string[] {
  return Array.isArray(v) ? v.filter((x): x is string => typeof x === "string").slice(-most).map((x) => x.replace(/[`\r\n]/g, "").slice(0, 200)).filter(Boolean) : [];
}

function contextList(raw: string | null, most = 5): string[] {
  try {
    return lines(JSON.parse(raw ?? "[]"), most);
  } catch {
    return [];
  }
}

/** A user agent as a person names it: `Chrome 131 on macOS`, or nothing for one it can't tell. */
export function browserOf(ua: string): string | undefined {
  const v = (re: RegExp) => re.exec(ua)?.[1];
  const name = v(/Edg(?:e|A|iOS)?\/(\d+)/)
    ? `Edge ${v(/Edg(?:e|A|iOS)?\/(\d+)/)}`
    : v(/(?:Firefox|FxiOS)\/(\d+)/)
      ? `Firefox ${v(/(?:Firefox|FxiOS)\/(\d+)/)}`
      : v(/(?:Chrome|CriOS)\/(\d+)/)
        ? `Chrome ${v(/(?:Chrome|CriOS)\/(\d+)/)}`
        : v(/Version\/(\d+)[\d.]* (?:Mobile\/\S+ )?Safari\//)
          ? `Safari ${v(/Version\/(\d+)[\d.]* (?:Mobile\/\S+ )?Safari\//)}`
          : undefined;
  if (!name) return undefined;
  const os = /iPhone|iPad/.test(ua) ? "iOS" : /Android/.test(ua) ? "Android" : /Mac OS X/.test(ua) ? "macOS" : /Windows/.test(ua) ? "Windows" : /CrOS/.test(ua) ? "ChromeOS" : /Linux/.test(ua) ? "Linux" : "";
  return os ? `${name} on ${os}` : name;
}

const plural = (n: number, one: string) => `${n} ${one}${n === 1 ? "" : "s"}`;

/** What happened on the page: `3 steps, 1 error, 2 failed requests`. */
export function contextSummary(f: PreviewFeedback): string {
  return [
    f.steps?.length ? plural(f.steps.length, "step") : "",
    f.errors?.length ? plural(f.errors.length, "error") : "",
    f.requests?.length ? plural(f.requests.length, "failed request") : "",
  ]
    .filter(Boolean)
    .join(", ");
}

/** What waits on the preview for the note, by the tokens its link carries. */
function kept(params: URLSearchParams): Pick<PreviewFeedback, "screen" | "through" | "recording"> {
  const token = (k: string, prefix: string) => (new RegExp(`^${prefix}_[a-z2-7]{24}$`).test(params.get(k) ?? "") ? (params.get(k) ?? undefined) : undefined);
  return { screen: token("fb_screen", "rsc"), through: token("fb_through", "rrq"), recording: token("fb_recording", "rrc") };
}

/** The feedback from `?fb_path=…&fb_selector=…&fb_note=…`, or none: how the button hands a note
 * over where the preview keeps no drafts (it opens roll with `fb_draft` otherwise, `draftFrom`).
 * Read from the raw query: the router's own parsing would turn a note of `42` into a number. */
export function feedbackFrom(query: string): PreviewFeedback | undefined {
  const params = new URLSearchParams(query);
  const s = (k: string) => params.get(k) ?? "";
  if (!s("fb_note").trim()) return undefined;
  return {
    path: s("fb_path"),
    selector: s("fb_selector"),
    box: s("fb_box") || undefined,
    viewport: s("fb_viewport") || undefined,
    note: s("fb_note"),
    errors: contextList(params.get("fb_errors")),
    steps: contextList(params.get("fb_steps"), 20),
    requests: contextList(params.get("fb_requests")),
    browser: browserOf(s("fb_ua").slice(0, 300)),
    ...kept(params),
  };
}

/** The draft a preview page's button kept on roll for this window (`?fb_draft=rdr_…`), or none:
 * the link carries only its token, never the note. */
export function draftFrom(query: string): string | undefined {
  const draft = new URLSearchParams(query).get("fb_draft") ?? "";
  return /^rdr_[a-z2-7]{24}$/.test(draft) ? draft : undefined;
}

/** A draft read from roll as the note it carries. Its words are the page's, as the address's
 * were (a fork's preview's code can send any): strings shown and cut, each list kept inert. */
export function feedbackOf(d: NoteDraft, query: string): PreviewFeedback {
  return {
    path: d.path,
    selector: d.selector,
    box: d.box || undefined,
    viewport: d.viewport || undefined,
    note: d.note,
    errors: lines(d.errors),
    steps: lines(d.steps, 20),
    requests: lines(d.requests),
    browser: browserOf(d.ua.slice(0, 300)),
    ...kept(new URLSearchParams(query)),
    draft: d.draft,
  };
}

/** The note a preview page's button handed roll for `preview`: read from roll by its draft's
 * token, or from the address where the preview keeps no drafts. `gone`: the link names a draft
 * that no longer waits (its note was posted, or its half hour ended). */
export function useFeedback(preview: string | undefined, query: string): { feedback?: PreviewFeedback; loading: boolean; gone: boolean; error?: string } {
  const draft = draftFrom(query);
  // `null`: asked, and none waits.
  const [read, setRead] = useState<{ draft: string; got: NoteDraft | null } | { draft: string; error: string } | undefined>();
  useEffect(() => {
    if (!preview || !draft) return;
    let live = true;
    noteDraft(preview, draft)
      .then((got) => live && setRead({ draft, got }))
      .catch((e: unknown) => live && setRead({ draft, error: errorText(e) }));
    return () => {
      live = false;
    };
  }, [preview, draft]);
  if (!draft || !preview) return { feedback: feedbackFrom(query), loading: false, gone: false };
  const mine = read?.draft === draft ? read : undefined;
  if (!mine) return { loading: true, gone: false };
  if ("error" in mine) return { loading: false, gone: false, error: mine.error };
  return mine.got ? { feedback: feedbackOf(mine.got, query), loading: false, gone: false } : { loading: false, gone: true };
}

/** The page a preview page's Review opened roll for (`?fb_page=<page key>`, `""` the first page),
 * or none: the sheet shows that page's review with its Accept. */
export function reviewPageFrom(query: string): string | undefined {
  const page = new URLSearchParams(query).get("fb_page");
  return page !== null && page.length <= 2000 && ![...page].some((c) => c.charCodeAt(0) < 32 || c.charCodeAt(0) === 127) ? page : undefined;
}

/** The note a preview page's Reply or Resolve opened roll for (`?fb_reply=` / `?fb_resolve=<review
 * id>`), or none: the sheet shows its thread with both. */
export function resolveFrom(query: string): string | undefined {
  const params = new URLSearchParams(query);
  const id = (params.get("fb_resolve") ?? params.get("fb_reply") ?? "").trim();
  return /^[A-Za-z0-9_-]{1,64}$/.test(id) ? id : undefined;
}

const REPLY = "**Reply on the preview** · ";

/** A reply's review body: the note it answers (its review id), then the reply
 * (`roll_previews::notes::parse_reply` reads it back). */
export function replyBody(note: string, text: string): string {
  return `${REPLY}\`${note}\`\n\n${text.trim().slice(0, 2000)}`;
}

/** The note a review replies to, and the reply, if it is one. */
export function replyOf(body: string): { note: string; text: string } | undefined {
  const at = body.indexOf("\n\n");
  if (at < 0 || !body.startsWith(REPLY)) return undefined;
  const id = body.slice(REPLY.length, at).match(/^`([A-Za-z0-9_-]{1,64})`$/)?.[1];
  const text = body.slice(at + 2).trim();
  return id && text ? { note: id, text } : undefined;
}

/** The review's body: where on the preview, then the note, then (when kept) what went wrong on the
 * page, after the `<sub>` line so it's never read back as the note (`roll_previews::notes::parse`).
 * The page's own names (its path, the element's selector, its errors) come from the preview's
 * code, so they're kept to one inert line each. */
export function feedbackBody(p: Preview, f: PreviewFeedback, note: string, withContext = true): string {
  const path = "/" + f.path.replace(/^\/+/, "").replace(/[\s()<>[\]`]/g, "").slice(0, 300);
  const selector = f.selector.replace(/[`\r\n]/g, "").slice(0, 200);
  const where = p.url ? `[\`${path}\`](${p.url.replace(/\/+$/, "")}${path})` : `\`${path}\``;
  const meta = [f.viewport && /^\d+x\d+$/.test(f.viewport) ? `${f.viewport} viewport` : "", f.browser ?? "", `roll preview ${p.id}`].filter(Boolean).join(" · ");
  const body = `**Feedback on the preview** · ${where}${selector ? ` · \`${selector}\`` : ""}\n\n${note.trim().slice(0, 4000)}\n\n<sub>${meta}</sub>`;
  const summary = contextSummary(f);
  if (!withContext || !summary) return body;
  const did = (f.steps ?? []).map((x, i) => `${i + 1}. \`${x}\``);
  const lines = [...(f.errors ?? []).map((e) => `- error: \`${e}\``), ...(f.requests ?? []).map((r) => `- \`${r}\``)];
  const parts = [did.length ? `What they did:\n\n${did.join("\n")}` : "", lines.join("\n")].filter(Boolean);
  return `${body}\n\n<details><summary>On the page: ${summary}</summary>\n\n${parts.join("\n\n")}\n\n</details>`;
}

/** The note the preview page's button sent, to post on the change as a comment review, or on a
 * preview of no change (a branch's, main's, a Git URL service's) as the preview's own note. */
export function FeedbackForm({ preview: p, feedback: f, onPosted }: { preview: Preview; feedback: PreviewFeedback; onPosted?: () => void }) {
  const [note, setNote] = useState(f.note);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [posted, setPosted] = useState(false);
  const [withContext, setWithContext] = useState(true);
  const [withScreen, setWithScreen] = useState(true);
  const [withThrough, setWithThrough] = useState(true);
  const [withRecording, setWithRecording] = useState(true);
  // Posted, but its picture didn't stay with it (gone past its half hour): said, the note stands.
  const [screenLost, setScreenLost] = useState<string | null>(null);
  const summary = contextSummary(f);
  const change = p.number && p.repo ? `/dashboard/code/${p.repo}/changes/${p.number}` : null;
  if (posted)
    return (
      <p className="rounded-lg border border-line bg-panel px-3 py-2 text-[12px] text-soft">
        Posted on the {p.change ? "change" : "preview"}
        {screenLost && ` without your screen's picture (${screenLost})`}
        {p.change && change && (
          <>
            {" · "}
            <a href={change} className="text-accent hover:underline">
              open it
            </a>
          </>
        )}
        .
      </p>
    );
  return (
    <form
      className="space-y-2 rounded-lg border border-line bg-panel p-3"
      onSubmit={async (e) => {
        e.preventDefault();
        if (!note.trim() || busy) return;
        setBusy(true);
        try {
          const body = feedbackBody(p, f, note, withContext);
          const review = p.change ? await codeApi.submitReview(p.change, { verdict: "comment", body }) : await previewsApi.postNote(p.id, body);
          // roll has the note: its draft is claimed first, so the page lets go of the text (one
          // that doesn't claim leaves the page keeping it, and the note stands all the same).
          if (f.draft) await previewsApi.claimDraft(p.id, review.id, f.draft).catch(() => {});
          let lost: string | null = null;
          if (f.screen && withScreen) await previewsApi.attachScreen(p.id, review.id, f.screen).catch((err: unknown) => (lost = errorText(err)));
          // Their requests through roll: the note stands without them (gone past their half hour).
          if (f.through && withThrough) await previewsApi.attachRequests(p.id, review.id, f.through).catch(() => {});
          // Their session replay: the note stands without it too.
          if (f.recording && withRecording) await previewsApi.attachRecording(p.id, review.id, f.recording).catch(() => {});
          // A kept session's moment: the note is about it, so its replay goes with it.
          if (f.session) await previewsApi.attachSession(p.id, review.id, f.session.id, f.session.at).catch(() => {});
          setScreenLost(lost);
          setPosted(true);
          if (!lost) onPosted?.();
        } catch (err) {
          setError(errorText(err));
        } finally {
          setBusy(false);
        }
      }}
    >
      <div className="flex items-center gap-2 text-[12px] text-soft">
        <MessageSquare className="size-3.5 text-muted" strokeWidth={1.5} />
        {f.session ? "A note on this moment of the session" : "Feedback from the preview"}
      </div>
      <p className="truncate font-mono text-[11px] text-subtle" title={[f.path, f.selector].filter(Boolean).join(" · ")}>
        {[f.path, f.selector].filter(Boolean).join(" · ")}
      </p>
      <MentionTextarea
        project={p.project}
        value={note}
        onValue={setNote}
        aria-label="Feedback"
        maxLength={4000}
        className="min-h-20 w-full rounded-md border border-line-2 bg-canvas px-2 py-1.5 text-[12.5px] outline-none transition-colors focus:border-accent/60"
      />
      {summary && (
        <div className="space-y-1 text-[11.5px]">
          <label className="flex items-center gap-2 text-soft">
            <input type="checkbox" checked={withContext} onChange={(e) => setWithContext(e.target.checked)} className="accent-accent" />
            Include what happened on the page ({summary})
          </label>
          <ul className={`ml-5 space-y-0.5 font-mono text-[10.5px] break-words ${withContext ? "text-subtle" : "text-subtle/50 line-through"}`}>
            {[...(f.steps ?? []), ...(f.errors ?? []), ...(f.requests ?? [])].map((x) => (
              <li key={x}>{x}</li>
            ))}
          </ul>
        </div>
      )}
      {f.screen && (
        <label className="flex items-center gap-2 text-[11.5px] text-soft">
          <input type="checkbox" checked={withScreen} onChange={(e) => setWithScreen(e.target.checked)} className="accent-accent" />
          Attach the picture you took of your screen
        </label>
      )}
      {f.through && (
        <label className="flex items-center gap-2 text-[11.5px] text-soft">
          <input type="checkbox" checked={withThrough} onChange={(e) => setWithThrough(e.target.checked)} className="accent-accent" />
          Attach your requests through roll (the two minutes before the note)
        </label>
      )}
      {f.recording && (
        <label className="flex items-center gap-2 text-[11.5px] text-soft">
          <input type="checkbox" checked={withRecording} onChange={(e) => setWithRecording(e.target.checked)} className="accent-accent" />
          Attach the replay of your last minute on the page (nothing you typed is in it)
        </label>
      )}
      <div className="flex items-center justify-end gap-2">
        {error && <span className="mr-auto text-[11.5px] text-danger">{error}</span>}
        <button type="submit" disabled={busy || !note.trim()} className="h-7 rounded-md bg-accent px-2.5 text-[12px] font-medium text-white disabled:opacity-40">
          {busy ? "Posting…" : "Post on the change"}
        </button>
      </div>
    </form>
  );
}

/** A note from the preview page's button in a small window of its own (Vercel's comments post in
 * place): the preview read, the note's form alone, and the window closed once it's posted. */
export function NotePopup({ preview, query, close = () => window.close() }: { preview?: string; query: string; close?: () => void }) {
  const { feedback: f, loading, gone, error: draftError } = useFeedback(preview, query);
  const [p, setP] = useState<Preview | null>(null);
  const [previewError, setError] = useState<string | null>(null);
  const error = previewError ?? draftError ?? null;
  useEffect(() => {
    if (!preview) return;
    let live = true;
    previewsApi
      .get(preview)
      .then((x) => live && setP(x))
      .catch((e: unknown) => live && setError(errorText(e)));
    return () => {
      live = false;
    };
  }, [preview]);
  return (
    <div className="mx-auto w-full max-w-md space-y-3 px-4 py-5">
      <div className="flex items-center gap-2 text-[13px] font-semibold tracking-[-0.04em]">
        <HorizonMark size={16} interactive={false} />
        <span className="truncate">{p ? `Note on ${p.title || p.slug}` : "Note"}</span>
      </div>
      {gone ? (
        <p className="text-[12.5px] text-muted">This note isn't waiting any more: it was posted already, or its half hour ended. The page still has what you wrote, so send it again from there.</p>
      ) : error ? (
        <p className="text-[12.5px] text-danger">{error}</p>
      ) : !preview || (!f && !loading) ? (
        <p className="text-[12.5px] text-muted">This link doesn't carry a note.</p>
      ) : !p || !f ? (
        <p className="shimmer text-[12.5px] text-muted">Opening the preview…</p>
      ) : (
        <FeedbackForm preview={p} feedback={f} onPosted={() => setTimeout(close, 900)} />
      )}
    </div>
  );
}
