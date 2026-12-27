import { ArrowLeft, ChevronRight, ExternalLink, FileText, Tag, X } from "lucide-react";
import { useEffect, useRef, useState, type KeyboardEvent } from "react";
import type { IssueTemplate, IssueTemplates } from "@/lib/repo-templates";
import { DialogSheet, DialogTitle } from "../agents/ui/dialog";
import { Picker } from "../agents/ui/picker";
import { primary } from "../ui";
import { PrioritySelect } from "./priority-field";
import { labelColor } from "./label-marks";

const icon = "grid size-8 shrink-0 place-items-center rounded-lg text-subtle transition-colors hover:bg-fg/[0.06] hover:text-fg";

/**
 * A new issue, over the page: a title, what it's about, and its priority and labels as two small
 * choices under them. Closing it keeps what was written until the page is left.
 */
export function NewIssue({
  open,
  name,
  known,
  templates,
  busy,
  onCreate,
  onClose,
}: {
  open: boolean;
  /** The repository's. */
  name: string;
  /** Labels the repo's issues carry now (picked first; a new one is typed). */
  known: string[];
  /** The repo's issue templates (undefined while they're read): one fills the form, several (or
   *  `config.yml`'s links) are offered first. */
  templates: IssueTemplates | undefined;
  busy: boolean;
  /** Whether it was made: one that wasn't stays open with what was typed. */
  onCreate: (body: { title: string; body: string; labels: string[]; priority: number }) => Promise<boolean>;
  onClose: () => void;
}) {
  const [title, setTitle] = useState("");
  const [body, setBody] = useState("");
  const [labels, setLabels] = useState<string[]>([]);
  const [priority, setPriority] = useState(2);
  // The template it started from ("blank": none); typing keeps what's there when templates arrive late.
  const [from, setFrom] = useState<IssueTemplate | "blank" | null>(null);
  const [touched, setTouched] = useState(false);
  const made = useRef(false);
  const titleRef = useRef<HTMLInputElement>(null);
  const start = (t: IssueTemplate | "blank") => {
    setFrom(t);
    setTitle(t === "blank" ? "" : t.title);
    setBody(t === "blank" ? "" : t.body);
    setLabels(t === "blank" ? [] : t.labels);
    // The caret after a template's title prefix ("[Bug]: "), ready to type.
    requestAnimationFrame(() => {
      const el = titleRef.current;
      if (!el) return;
      el.focus();
      el.setSelectionRange(el.value.length, el.value.length);
    });
  };
  const options: (IssueTemplate | "blank")[] = templates ? [...templates.templates, ...(templates.blank ? (["blank"] as const) : [])] : [];
  // GitHub's chooser: more than one way to start, or links elsewhere to show.
  const chooser = !!templates && (options.length > 1 || templates.links.length > 0);
  useEffect(() => {
    if (!open || from || touched || !templates || chooser) return;
    start(options[0] ?? "blank");
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open, templates]);
  const choosing = chooser && !from && !touched;
  const template = from && from !== "blank" ? from : null;

  const edit = <T,>(set: (v: T) => void) => (v: T) => {
    setTouched(true);
    set(v);
  };
  const ready = !!title.trim() && !busy;
  const create = async () => {
    if (!ready) return;
    if (!(await onCreate({ title: title.trim(), body, labels, priority }))) return;
    made.current = true;
    onClose();
  };
  /** Gone from the screen: what was made, or never touched, starts over next time. */
  const gone = () => {
    if (!made.current && touched) return;
    made.current = false;
    setFrom(null);
    setTouched(false);
    setTitle("");
    setBody("");
    setLabels([]);
    setPriority(2);
  };

  return (
    <DialogSheet
      open={open}
      onClose={onClose}
      onExited={gone}
      busy={busy}
      className="row-start-2 flex max-h-[calc(100dvh-1.5rem)] w-[min(44rem,100%)] min-w-0 flex-col rounded-2xl border border-line-2 bg-sheet text-fg shadow-sheet inset-shadow-highlight"
    >
      <header className="flex items-center gap-1.5 py-3 pr-3 pl-5 text-[13px]">
        <span className="min-w-0 truncate text-muted">{name}</span>
        <ChevronRight aria-hidden className="size-3.5 shrink-0 text-subtle" strokeWidth={1.5} />
        <DialogTitle className="shrink-0 font-medium">New issue</DialogTitle>
        {template && !choosing && (
          <span title={template.path} className="ml-2 flex min-w-0 items-center gap-1.5 text-muted">
            <FileText className="size-3.5 shrink-0" strokeWidth={1.5} /> <span className="truncate">{template.name}</span>
          </span>
        )}
        {template && !touched && (chooser || templates?.blank) && (
          <button type="button" onClick={() => (chooser ? setFrom(null) : start("blank"))} className="ml-1 inline-flex min-h-6 shrink-0 items-center gap-1 rounded-md px-1.5 text-muted hover:bg-fg/[0.06] hover:text-fg">
            {chooser && <ArrowLeft className="size-3.5" strokeWidth={1.5} />}
            {chooser ? "Choose another" : "Start blank"}
          </button>
        )}
        <button type="button" onClick={onClose} disabled={busy} aria-label="Close" className={`${icon} ml-auto`}>
          <X className="size-4" strokeWidth={1.5} />
        </button>
      </header>

      {choosing ? (
        <ul aria-label="Ways to start" className="overflow-y-auto px-2 pb-2">
          {options.map((t, n) => (
            <li key={t === "blank" ? "" : t.path}>
              {/* Focus lands on the first choice: the chooser can replace a form that just had it. */}
              <button type="button" autoFocus={n === 0} onClick={() => start(t)} className={way}>
                <span className="text-[14px] font-medium">{t === "blank" ? "Blank issue" : t.name}</span>
                <span className="text-[13px] text-muted">{t === "blank" ? "Start from nothing" : t.about || t.path}</span>
              </button>
            </li>
          ))}
          {templates.links.map((l) => (
            <li key={l.url}>
              <a href={l.url} target="_blank" rel="noopener noreferrer" className={way}>
                <span className="flex items-center gap-1.5 text-[14px] font-medium">
                  {l.name} <ExternalLink className="size-3.5 text-subtle" strokeWidth={1.5} />
                </span>
                {l.about && <span className="text-[13px] text-muted">{l.about}</span>}
              </a>
            </li>
          ))}
        </ul>
      ) : (
        <form
          className="flex min-h-0 flex-col"
          onSubmit={(e) => {
            e.preventDefault();
            void create();
          }}
          onKeyDown={(e: KeyboardEvent) => {
            if (e.key !== "Enter" || !(e.metaKey || e.ctrlKey)) return;
            e.preventDefault();
            void create();
          }}
        >
          <div className="min-h-0 overflow-y-auto px-5">
            <input
              ref={titleRef}
              autoFocus
              value={title}
              onChange={(e) => edit(setTitle)(e.target.value)}
              placeholder="What needs doing?"
              aria-label="Title"
              maxLength={256}
              className="block w-full bg-transparent pt-1 pb-2 text-[19px] font-semibold tracking-[-0.025em] outline-none placeholder:text-subtle"
            />
            <textarea
              value={body}
              onChange={(e) => edit(setBody)(e.target.value)}
              placeholder="Add a description"
              aria-label="Description"
              className="block min-h-36 w-full resize-none bg-transparent pb-4 text-[14px]/6 field-sizing-content outline-none placeholder:text-subtle"
            />
          </div>
          <footer className="flex flex-wrap items-center gap-2 border-t border-line py-3 pr-3 pl-4">
            <PrioritySelect value={priority} onChange={edit(setPriority)} className="gap-2" />
            <Picker
              label="Labels"
              multiple
              value={labels}
              onChange={edit(setLabels)}
              options={[...new Set([...known, ...labels])].map((l) => ({ id: l, label: l, color: labelColor(l) }))}
              custom
              recents="code/work-labels"
              className="min-w-0"
              pill={{
                className: "inline-flex h-7 max-w-full cursor-pointer items-center gap-2 rounded-md px-1.5 text-[12px] text-muted outline-none transition-colors hover:bg-fg/[0.06] hover:text-fg data-popup-open:bg-fg/[0.06] data-popup-open:text-fg",
                shows: labels.length ? (
                  <>
                    <span aria-hidden className="flex -space-x-0.5">
                      {labels.slice(0, 4).map((l) => (
                        <span key={l} className="size-2.5 rounded-full ring-2 ring-sheet" style={{ background: labelColor(l) }} />
                      ))}
                    </span>
                    <span className="truncate">{labels.length > 2 ? `${labels.length} labels` : labels.join(", ")}</span>
                  </>
                ) : (
                  <>
                    <Tag className="size-3.5" strokeWidth={1.5} /> Labels
                  </>
                ),
              }}
            />
            <button type="submit" disabled={!ready} title="Or press Enter with ⌘ or Ctrl" className={`${primary} ml-auto h-8`}>
              {busy ? <span className="shimmer">Creating…</span> : "Create issue"}
            </button>
          </footer>
        </form>
      )}
    </DialogSheet>
  );
}

const way = "flex w-full flex-col items-start gap-0.5 rounded-lg px-3 py-2.5 text-left outline-none transition-colors hover:bg-fg/[0.05] focus-visible:bg-fg/[0.05]";
