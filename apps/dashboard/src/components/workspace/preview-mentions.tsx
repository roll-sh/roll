import { type TextareaHTMLAttributes, useEffect, useId, useMemo, useRef, useState } from "react";
import { mentionAt, mentionParts, opensPreviews, pickMention, suggest } from "@/lib/preview-mentions";
import { type Member, workspaceApi } from "@/lib/workspace-api";

/** Each project's members, read once a minute at most and shared by every composer and note. */
const read = new Map<string, { at: number; members: Promise<Member[]> }>();

/** The project's members (`GET /v1/workspace/projects/{id}/members`), once `want`; none when they
 * can't be read (the operator's project, or a role that doesn't list them). */
export function useMembers(project: string | undefined, want = true): Member[] {
  const [members, setMembers] = useState<Member[]>([]);
  useEffect(() => {
    if (!project || !want) return;
    let live = true;
    let r = read.get(project);
    if (!r || Date.now() - r.at > 60_000) {
      r = { at: Date.now(), members: workspaceApi.members(project).catch(() => []) };
      read.set(project, r);
    }
    void r.members.then((m) => live && setMembers(m));
    return () => {
      live = false;
    };
  }, [project, want]);
  return members;
}

/** A note's or a reply's words, each `@handle` of a member who opens previews (whom roll mails)
 * shown as a mention. `by`: its author, when roll code counts the words outside the team (a guest's,
 * a reader's who can't push): they mention only if the author is such a member themselves, as roll
 * decides (docs/previews.md, "Mentions"); a guest (`guest:…`) never is. */
export function MentionText({ text, project, by }: { text: string; project: string | undefined; by?: string }) {
  const wanted = text.includes("@");
  const members = useMembers(project, wanted);
  const known = useMemo(() => new Set(members.filter(opensPreviews).map((m) => m.handle.toLowerCase())), [members]);
  if (!wanted || (by !== undefined && !known.has(by.toLowerCase()))) return <>{text}</>;
  return (
    <>
      {mentionParts(text, known).map((p, i) =>
        p.mention ? (
          <span key={i} className="font-medium text-accent">
            {p.text}
          </span>
        ) : (
          p.text
        ),
      )}
    </>
  );
}

/** A note's composer: typing `@` suggests the project's members who can open its previews
 * (Vercel's comments); ↑ ↓ choose, Enter or Tab picks, Escape closes. */
export function MentionTextarea({
  project,
  value,
  onValue,
  ...rest
}: { project: string | undefined; value: string; onValue: (v: string) => void } & Omit<TextareaHTMLAttributes<HTMLTextAreaElement>, "value" | "onChange">) {
  const ref = useRef<HTMLTextAreaElement>(null);
  const [at, setAt] = useState<{ start: number; query: string } | undefined>();
  const [active, setActive] = useState(0);
  const [asked, setAsked] = useState(false);
  const members = useMembers(project, asked);
  const list = at ? suggest(members, at.query) : [];
  const id = useId();
  const look = (el: HTMLTextAreaElement) => {
    const found = el.selectionStart === el.selectionEnd ? mentionAt(el.value, el.selectionStart) : undefined;
    if (found) setAsked(true);
    if (found?.start !== at?.start || found?.query !== at?.query) setActive(0);
    setAt(found);
  };
  const pick = (m: Member) => {
    const el = ref.current;
    if (!el || !at) return;
    const next = pickMention(value, at.start, el.selectionStart, m.handle);
    onValue(next.text);
    setAt(undefined);
    requestAnimationFrame(() => {
      el.focus();
      el.setSelectionRange(next.caret, next.caret);
    });
  };
  return (
    <div className="relative">
      <textarea
        {...rest}
        ref={ref}
        value={value}
        aria-controls={list.length ? id : undefined}
        aria-autocomplete="list"
        aria-activedescendant={list.length ? `${id}-${active}` : undefined}
        onChange={(e) => {
          onValue(e.target.value);
          look(e.target);
        }}
        onSelect={(e) => look(e.currentTarget)}
        onBlur={() => setAt(undefined)}
        onKeyDown={(e) => {
          if (!list.length) return;
          if (e.key === "ArrowDown" || e.key === "ArrowUp") {
            e.preventDefault();
            setActive((i) => (i + (e.key === "ArrowDown" ? 1 : list.length - 1)) % list.length);
          } else if (e.key === "Enter" || e.key === "Tab") {
            e.preventDefault();
            pick(list[Math.min(active, list.length - 1)]);
          } else if (e.key === "Escape") {
            e.preventDefault();
            setAt(undefined);
          }
        }}
      />
      {list.length > 0 && (
        <ul
          id={id}
          role="listbox"
          aria-label="Mention someone on the project"
          className="rise absolute left-0 top-full z-30 mt-1 w-56 overflow-hidden rounded-lg border border-line-2 bg-popover p-1 shadow-pop inset-shadow-highlight"
        >
          {list.map((m, i) => (
            <li
              key={m.user}
              id={`${id}-${i}`}
              role="option"
              aria-selected={i === active}
              onMouseDown={(e) => {
                e.preventDefault();
                pick(m);
              }}
              onMouseEnter={() => setActive(i)}
              className={`flex cursor-pointer items-center justify-between gap-2 rounded-md px-2 py-1 text-[12px] ${i === active ? "bg-fg/[0.06] text-fg" : "text-soft"}`}
            >
              <span className="truncate">@{m.handle}</span>
              <span className="text-[11px] text-subtle">{m.role}</span>
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}
