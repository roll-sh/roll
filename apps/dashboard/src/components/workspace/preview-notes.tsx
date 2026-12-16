import { useEffect, useRef, useState } from "react";
import { NOTE_PRIORITIES, previewsApi, type NotePriority, type ProjectNote } from "@/lib/previews-api";
import { Connecting } from "../loading";
import { MentionText } from "./preview-mentions";
import { AssignmentTags, Option, Picker, PRIORITY_LABEL } from "./preview-note-assign";
import { errorText, previewOf, since } from "./previews-common";

/** Notes a page of the project's holds. */
const PAGE = 50;

/**
 * The project's open notes across its previews (Vercel's comments inbox): newest first, each with
 * its page, who left it and the preview it's on. Pressing one opens that preview's sheet with the
 * note's thread, where it's answered or resolved.
 *
 * A note's words are shown as text and nothing else. One from outside the team (a share link's
 * guest, or any note on a fork's preview, whose page's code chose its path) says so.
 *
 * `stamp` changes when the list's counts do, or a note was resolved here: the notes are read again.
 */
export function ProjectNotes({ projectId, stamp, open, onOpen }: { projectId: string; stamp: string; open: { preview: string; note: string } | null; onOpen: (n: ProjectNote) => void }) {
  const [only, setOnly] = useState<"open" | "unanswered" | "mine">("open");
  const [priority, setPriority] = useState<NotePriority | undefined>();
  // What the list is asked for: "Assigned to you" is every open note of yours, answered or not.
  const asked = { state: only === "unanswered" ? ("unanswered" as const) : ("open" as const), assignee: only === "mine" ? "me" : undefined, priority, limit: PAGE };
  const [notes, setNotes] = useState<ProjectNote[] | null>(null);
  const [next, setNext] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [more, setMore] = useState(false);
  // The read the list now shows: a slower, older one is dropped.
  const turn = useRef(0);

  useEffect(() => {
    const mine = ++turn.current;
    previewsApi.projectNotes(projectId, asked).then(
      (page) => {
        if (mine !== turn.current) return;
        setNotes(page.notes);
        setNext(page.next);
        setError(null);
      },
      (e) => mine === turn.current && setError(errorText(e)),
    );
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [projectId, only, priority, stamp]);

  const loadMore = async () => {
    if (!next) return;
    const mine = turn.current;
    setMore(true);
    try {
      const page = await previewsApi.projectNotes(projectId, { ...asked, after: next });
      if (mine !== turn.current) return;
      setNotes((n) => [...(n ?? []), ...page.notes]);
      setNext(page.next);
    } catch (e) {
      setError(errorText(e));
    } finally {
      setMore(false);
    }
  };

  const tab = (value: "open" | "unanswered" | "mine", label: string) => (
    <button
      onClick={() => setOnly(value)}
      aria-pressed={only === value}
      className={`h-7 rounded-md border px-2 text-[11.5px] transition-colors ${only === value ? "border-line-3 bg-fg/[0.07] text-fg" : "border-line-2 text-muted hover:text-fg"}`}
    >
      {label}
    </button>
  );

  return (
    <section aria-label="Notes" className="rise">
      <div className="mt-4 flex items-center gap-1" role="group" aria-label="Show notes">
        {tab("open", "All open")}
        {tab("unanswered", "Unanswered")}
        {tab("mine", "Assigned to you")}
        <Picker
          name="Filter by priority"
          label={priority ? `Priority: ${PRIORITY_LABEL[priority].toLowerCase()}` : "Any priority"}
          className={`h-7 rounded-md border px-2 text-[11.5px] transition-colors ${priority ? "border-line-3 bg-fg/[0.07] text-fg" : "border-line-2 text-muted hover:text-fg"}`}
        >
          {(close) =>
            [undefined, ...NOTE_PRIORITIES].map((p) => (
              <Option
                key={p ?? "any"}
                picked={p === priority}
                onPick={() => {
                  close();
                  setPriority(p);
                }}
              >
                {p ? PRIORITY_LABEL[p] : "Any priority"}
              </Option>
            ))
          }
        </Picker>
      </div>
      {error && <p className="mt-3 rounded-lg border border-danger/40 bg-danger/10 px-3 py-2 text-[12px] text-danger">Notes didn't load: {error}</p>}
      {!notes && !error && (
        <div className="mt-6 text-[12.5px] text-subtle">
          <Connecting shape="lines" rows={2} label="Loading…" />
        </div>
      )}
      {notes && notes.length === 0 && (
        <p className="mt-4 text-[12.5px] text-subtle">
          {priority
            ? `No open note here has priority ${PRIORITY_LABEL[priority].toLowerCase()}.`
            : only === "unanswered"
              ? "Every open note has an answer."
              : only === "mine"
                ? "No open note is assigned to you."
                : "No open notes. People leave them from the feedback button on a preview's pages, and they show here until someone resolves them."}
        </p>
      )}
      {notes && notes.length > 0 && (
        <ul className="mt-3 overflow-hidden rounded-xl border border-line-2 bg-panel inset-shadow-highlight" aria-label="Open notes">
          {notes.map((n) => (
            <NoteRow key={`${n.preview}:${n.id}`} note={n} project={projectId} open={open?.preview === n.preview && open.note === n.id} onOpen={() => onOpen(n)} />
          ))}
        </ul>
      )}
      {next && (
        <button
          onClick={() => void loadMore()}
          disabled={more}
          className="mt-3 h-7 rounded-md border border-line-2 bg-raised px-2.5 text-[12px] font-medium inset-shadow-highlight transition-colors hover:border-line-3 disabled:opacity-50"
        >
          {more ? "Loading…" : "Show older notes"}
        </button>
      )}
    </section>
  );
}

function NoteRow({ note: n, project, open, onOpen }: { note: ProjectNote; project: string; open: boolean; onOpen: () => void }) {
  const first = n.note.split("\n").find((l) => l.trim()) ?? "";
  const answers = n.replies.length;
  return (
    <li className={`relative border-t border-line first:border-t-0 transition-colors ${open ? "bg-fg/[0.06]" : "hover:bg-fg/[0.03]"}`}>
      <button
        onClick={onOpen}
        aria-label={`Note by ${n.by} on ${n.title}: ${first}`}
        aria-current={open || undefined}
        className="absolute inset-0 outline-none focus-visible:outline-2 focus-visible:outline-solid focus-visible:-outline-offset-2 focus-visible:outline-accent"
      />
      <div className="pointer-events-none relative px-3 py-2.5">
        <div className="flex items-center gap-2 text-[13px]">
          <span className="min-w-0 truncate font-medium text-soft">
            <MentionText text={first} project={project} by={n.outside ? n.by : undefined} />
          </span>
          {n.unanswered && (
            <span className="shrink-0 rounded border border-accent/40 px-1 text-[10.5px] text-accent" title="Nobody but its author has said anything under it yet">
              unanswered
            </span>
          )}
          {n.outside && (
            <span className="shrink-0 rounded border border-line-2 px-1 text-[10.5px] text-muted" title="Written by someone outside the team (a share link's guest, or left on a fork's preview): its words are shown as text only">
              outside the team
            </span>
          )}
          <AssignmentTags assignee={n.assignee} priority={n.priority} />
          {n.work && (
            <span className="shrink-0 rounded border border-line-2 px-1 font-mono text-[10.5px] text-muted tabular-nums" title="An issue was made of it">
              #{n.work.number}
            </span>
          )}
          <span className="ml-auto shrink-0 text-[11px] text-subtle" title={new Date(n.at).toLocaleString()}>
            {since(n.at)}
          </span>
        </div>
        <div className="mt-1 flex flex-wrap items-center gap-x-2 gap-y-0.5 text-[11.5px] text-muted">
          <span className="shrink-0">{n.by}</span>
          <span title={n.path} className="max-w-[260px] truncate font-mono text-[11px] text-subtle">{n.path}</span>
          <span title={n.title} className="min-w-0 truncate">{n.title}</span>
          <span className="shrink-0 font-mono text-[11px] text-subtle">{previewOf({ github_pr: n.github_pr, number: n.number, branch: n.branch })}</span>
          {answers > 0 && (
            <span className="shrink-0 text-subtle">
              <span className="font-mono tabular-nums">{answers}</span> {answers === 1 ? "reply" : "replies"}
            </span>
          )}
        </div>
      </div>
    </li>
  );
}
