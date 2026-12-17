import { useEffect, useId, useLayoutEffect, useMemo, useRef, useState, type KeyboardEvent, type RefObject, type TextareaHTMLAttributes } from "react";
import { Portrait } from "@/components/repo/avatar";
import { viewerBots, type MentionOption } from "@/lib/bots-api";
import { LiveBotAvatar } from "./live-avatar";
import { BotChip } from "./bot-chip";

/** The `@word` being typed at the caret, if any: where it starts and what's typed after the `@`. */
export function mentionAt(text: string, caret: number): { start: number; q: string } | null {
  const before = text.slice(0, caret);
  const m = /(^|[^\w@/.`])@([a-z0-9][a-z0-9-]*(?:\/[a-z0-9-]*)?)?$/i.exec(before);
  if (!m) return null;
  return { start: before.length - (m[2]?.length ?? 0) - 1, q: (m[2] ?? "").toLowerCase() };
}

/** Bots first, then people: the order the list shows and the arrows walk. */
export function ordered(options: readonly MentionOption[]): MentionOption[] {
  return [...options.filter((o) => o.kind === "bot"), ...options.filter((o) => o.kind === "person")];
}

/** Where the caret is in a textarea, in px from its top left (a mirror with the same text and styles). */
function caretPoint(el: HTMLTextAreaElement, index: number): { left: number; top: number; height: number } {
  const style = getComputedStyle(el);
  const mirror = document.createElement("div");
  for (const p of ["boxSizing", "width", "fontFamily", "fontSize", "fontWeight", "lineHeight", "letterSpacing", "paddingTop", "paddingRight", "paddingBottom", "paddingLeft", "borderTopWidth", "borderLeftWidth", "tabSize"] as const)
    mirror.style[p] = style[p];
  mirror.style.position = "absolute";
  mirror.style.visibility = "hidden";
  mirror.style.whiteSpace = "pre-wrap";
  mirror.style.overflowWrap = "break-word";
  mirror.textContent = el.value.slice(0, index);
  const mark = document.createElement("span");
  mark.textContent = "​";
  mirror.appendChild(mark);
  document.body.appendChild(mirror);
  const at = { left: mark.offsetLeft, top: mark.offsetTop - el.scrollTop, height: parseFloat(style.lineHeight) || 20 };
  mirror.remove();
  return at;
}

type Props = Omit<TextareaHTMLAttributes<HTMLTextAreaElement>, "value" | "onChange"> & {
  value: string;
  onValue: (v: string) => void;
  /** The repo whose people and bots can be mentioned (`owner/name`). */
  repo: string;
  /** Every bot the list has offered, by how it's written (`rev`, `acme/rev`): what a comment's acks are predicted from. */
  onBots?: (bots: Map<string, { owner: string; handle: string }>) => void;
  /** People only: where a mention tells a person but summons no bot (a review thread's comment). */
  peopleOnly?: boolean;
  /** The textarea, for a caller that focuses it. */
  inputRef?: RefObject<HTMLTextAreaElement | null>;
};

/**
 * A comment box that knows mentions (docs/code/bots.md §10.2.12): typing `@` opens a list at the
 * caret of the people and the bots this viewer can summon here, bots above people (marked by the
 * hexagon and "bot"), a bot that would hold now saying why. It's the keyboard's first: ↑ ↓ walk the
 * list, Enter or Tab puts the name in, Escape closes it until the next `@`. Floats as `pop`.
 */
export function MentionTextarea({ value, onValue, repo, onBots, onKeyDown, className = "", peopleOnly = false, inputRef, ...rest }: Props) {
  const own = useRef<HTMLTextAreaElement>(null);
  const ref = inputRef ?? own;
  const list = useId();
  const [caret, setCaret] = useState(0);
  const [dismissed, setDismissed] = useState<number | null>(null);
  const [found, setFound] = useState<{ q: string; options: MentionOption[] } | null>(null);
  const [active, setActive] = useState(0);
  const [place, setPlace] = useState<{ left: number; top: number; up: boolean } | null>(null);
  const cache = useRef(new Map<string, MentionOption[] | null>());
  const known = useRef(new Map<string, { owner: string; handle: string }>());

  const at = mentionAt(value, caret);
  const asking = at && at.start !== dismissed ? at : null;

  // Ask for the list as the word grows (120 ms after the last key; each word asked once).
  useEffect(() => {
    if (!asking) return;
    const q = asking.q;
    const had = cache.current.get(q);
    if (had !== undefined) return setFound(had ? { q, options: had } : null);
    const t = window.setTimeout(() => {
      viewerBots.mentionable(repo, q).then(
        (got) => {
          cache.current.set(q, got);
          for (const o of got ?? []) if (o.kind === "bot") known.current.set(o.name.toLowerCase(), { owner: o.owner ?? repo.split("/")[0], handle: o.name.split("/").pop()! });
          onBots?.(new Map(known.current));
          setFound((f) => (mentionAt(ref.current?.value ?? "", ref.current?.selectionStart ?? 0)?.q === q ? (got ? { q, options: got } : null) : f));
        },
        () => cache.current.set(q, null),
      );
    }, 120);
    return () => window.clearTimeout(t);
  }, [asking?.q, asking?.start, repo]); // eslint-disable-line react-hooks/exhaustive-deps

  const options = useMemo(
    () => (asking && found ? ordered(found.options.filter((o) => (!peopleOnly || o.kind === "person") && (o.name.toLowerCase().includes(asking.q) || o.display_name.toLowerCase().includes(asking.q)))) : []),
    [asking, found, peopleOnly],
  );
  const open = !!asking && options.length > 0;
  useEffect(() => setActive(0), [asking?.q, asking?.start]);

  useLayoutEffect(() => {
    const el = ref.current;
    if (!open || !el || !asking) return setPlace(null);
    const p = caretPoint(el, asking.start);
    const box = el.getBoundingClientRect();
    const below = box.top + p.top + p.height + 300 < window.innerHeight;
    setPlace({ left: Math.min(Math.max(0, p.left - 8), Math.max(0, el.clientWidth - 320)), top: below ? p.top + p.height + 6 : p.top - 6, up: !below });
  }, [open, asking?.start, value]); // eslint-disable-line react-hooks/exhaustive-deps

  const pick = (o: MentionOption) => {
    if (!asking) return;
    const end = asking.start + 1 + asking.q.length;
    const next = `${value.slice(0, asking.start)}@${o.name} ${value.slice(end)}`;
    const to = asking.start + o.name.length + 2;
    onValue(next);
    setDismissed(null);
    setCaret(to);
    requestAnimationFrame(() => {
      ref.current?.focus();
      ref.current?.setSelectionRange(to, to);
    });
  };

  const keys = (e: KeyboardEvent<HTMLTextAreaElement>) => {
    if (open && !e.nativeEvent.isComposing) {
      if (e.key === "ArrowDown" || e.key === "ArrowUp") {
        e.preventDefault();
        setActive((a) => (a + (e.key === "ArrowDown" ? 1 : -1) + options.length) % options.length);
        return;
      }
      if ((e.key === "Enter" && !e.metaKey && !e.ctrlKey) || e.key === "Tab") {
        e.preventDefault();
        pick(options[Math.min(active, options.length - 1)]);
        return;
      }
      if (e.key === "Escape") {
        e.preventDefault();
        setDismissed(asking!.start);
        return;
      }
    }
    onKeyDown?.(e);
  };

  const sync = () => setCaret(ref.current?.selectionStart ?? 0);
  const firstPerson = options.findIndex((o) => o.kind === "person");
  const firstBot = options.findIndex((o) => o.kind === "bot");

  return (
    <div className="relative">
      <textarea
        ref={ref}
        value={value}
        onChange={(e) => {
          onValue(e.target.value);
          setCaret(e.target.selectionStart);
        }}
        onKeyDown={keys}
        onKeyUp={sync}
        onClick={sync}
        onSelect={sync}
        onBlur={() => setDismissed(asking?.start ?? null)}
        role="combobox"
        aria-autocomplete="list"
        aria-expanded={open}
        aria-controls={open ? list : undefined}
        aria-activedescendant={open ? `${list}-${active}` : undefined}
        className={className}
        {...rest}
      />
      {open && place && (
        <div
          id={list}
          role="listbox"
          aria-label="Mention someone"
          className={`pop pop-in absolute z-50 max-h-[300px] w-[320px] max-w-[calc(100vw-48px)] overflow-y-auto overscroll-contain rounded-xl p-1 ${place.up ? "origin-bottom-left -translate-y-full [--pop-from:4px]" : "origin-top-left"}`}
          style={{ left: place.left, top: place.top }}
          onMouseDown={(e) => e.preventDefault()}
        >
          {options.map((o, i) => (
            <div key={`${o.kind}:${o.name}`}>
              {i === firstBot && <p className="px-2.5 pt-1.5 pb-1 text-[11px] font-medium text-subtle">Bots</p>}
              {i === firstPerson && <p className={`px-2.5 pb-1 text-[11px] font-medium text-subtle ${i > 0 ? "mt-1 border-t border-line pt-2" : "pt-1.5"}`}>People</p>}
              <div
                id={`${list}-${i}`}
                role="option"
                aria-selected={i === active}
                tabIndex={-1}
                onPointerMove={() => setActive(i)}
                onClick={() => pick(o)}
                onKeyDown={(e) => e.key === "Enter" && pick(o)}
                className={`flex cursor-default items-center gap-2.5 rounded-lg px-2.5 py-1.5 transition-colors duration-100 ${i === active ? "bg-fg/[0.06]" : ""}`}
              >
                {o.kind === "bot" ? (
                  <LiveBotAvatar owner={o.owner ?? repo.split("/")[0]} handle={o.name.split("/").pop()!} avatar={o.avatar} size={20} />
                ) : (
                  <Portrait name={o.name} size={20} />
                )}
                <span className="min-w-0 flex-1">
                  <span className="flex min-w-0 items-center gap-1.5">
                    <span className="truncate text-[13px] text-fg">{o.display_name || o.name}</span>
                    <span className="truncate font-mono text-[11.5px] text-muted">@{o.name}</span>
                    {o.kind === "bot" && <BotChip />}
                  </span>
                  {o.kind === "bot" && (o.hold || o.role) && <span className="block truncate text-[11.5px] text-subtle">{o.hold ? `on hold: ${o.hold}` : o.role}</span>}
                </span>
                {o.kind === "bot" && !o.hold && o.busy != null && (
                  <span className="shrink-0 font-mono text-[11px] text-subtle tabular-nums">{o.busy ? `${o.busy} running` : "free"}</span>
                )}
              </div>
            </div>
          ))}
        </div>
      )}
    </div>
  );
}
