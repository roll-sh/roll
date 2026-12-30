import { useEffect, useId, useLayoutEffect, useRef, useState, type KeyboardEvent as Pressed, type ReactNode, type Ref, type SyntheticEvent } from "react";
import { Check, ChevronDown, ChevronRight, CircleAlert, Plus, X } from "lucide-react";
import { useReducedMotion } from "@roll/brand";
import { Menu, MenuItem, MenuPopup, MenuTrigger } from "@/components/agents/ui/menu";
import { errorText, inWords } from "@/lib/error-text";
import { usePageAddress } from "./address";
import { readAmount } from "./amount";
import { Again, LONG, nextOf, refusal, Still, type Refusal } from "./doing";
import { heard, hearing } from "./heard";
import "./settings.css";

/**
 * The settings of every opened card: the sections in a list that stays, one column that's read from the
 * top, and each change saved as it's made. A page gives its sections and puts these pieces in them.
 */
export type Section = { id: string; title: string; children: ReactNode; /** A group starts with it: a gap above it in the list, where that's long. */ group?: boolean; /** Set apart, at the end. */ last?: boolean };
type Kept = { say: string; undo?: () => void; /** It wasn't saved, or nobody knows (`look`), and `undo` is the way on. */ failed?: boolean; look?: boolean; /** It's still on its way, since then. */ from?: number; n: number };

export type { Refusal };
/** What a server says, as a sentence of its own. */
const sentence = (said: string) => said.replace(/^(?!roll )[a-z]/, (c) => c.toUpperCase()).replace(/([^.!?])$/, "$1.");
/** Under the control that went back to what it was. */
export function Refused({ why, ...next }: Refusal) {
  return (
    <p className="ls-refused" role="alert">
      <CircleAlert />
      <span>{why}</span>
      <Again of={next} className="ls-button" />
    </p>
  );
}

/** What a change says once it's saved, with the way back. */
export function useKept() {
  const [kept, set] = useState<Kept | null>(null);
  useEffect(() => {
    if (!kept) return;
    // What went wrong stays until it's read, and what's on its way until it's there.
    if (kept.failed || kept.from !== undefined) return;
    const id = setTimeout(() => set(null), 6000);
    return () => clearTimeout(id);
  }, [kept]);
  const keep = (say = "Saved", undo?: () => void) => set((old) => ({ say, undo, n: (old?.n ?? 0) + 1 }));
  /**
   * Saves a change that's shown already. It says so when the server has it, with `undo` as the way back; when
   * it doesn't, `back` shows what was there before, and it says why and offers another try: with `refused`
   * or `heard` beside the control itself (`<Refused>`), unless that says it isn't there any more. `undone` is what it says
   * after the way back, asked once the server has that too: where not everything came back, that. It has no
   * limit: what takes long says that it's still going on. When no answer came back, nobody knows whether it's
   * saved, so it offers a look at what's there and not the same change again.
   */
  async function save(run: () => Promise<unknown>, how: { say?: string | (() => string); undo?: () => Promise<unknown>; undone?: () => string; back?: () => void; refused?: (it: Refusal) => boolean } = {}): Promise<void> {
    const { say = "Saved", undo, undone, back, refused = hearing() } = how;
    const from = performance.now();
    const slow = setTimeout(() => set((old) => ({ say: "", from, n: (old?.n ?? 0) + 1 })), LONG);
    try {
      await run();
      keep(typeof say === "string" ? say : say(), undo && (() => void save(undo, { say: undone ?? "Undone" })));
    } catch (e) {
      back?.();
      const it = refusal(e, "Not saved. " + sentence(inWords(errorText(e))), () => void save(run, { ...how, refused }));
      if (refused?.(it)) set((old) => (old?.from === from ? null : old));
      else set((old) => ({ say: it.why, undo: it.again, look: it.look, failed: true, n: (old?.n ?? 0) + 1 }));
    } finally {
      clearTimeout(slow);
    }
  }
  return { kept, keep, save, done: () => set(null) };
}

/** What became of the last change, with its way back, at the foot of the page it was made on. */
export function KeptNote({ kept }: { kept: ReturnType<typeof useKept> }) {
  if (!kept.kept) return null;
  return (
    <div className="ls-kept" role={kept.kept.failed ? "alert" : "status"} data-failed={kept.kept.failed || undefined} key={kept.kept.n}>
      {kept.kept.failed ? <CircleAlert /> : kept.kept.from === undefined && <Check />}
      <span>{kept.kept.from === undefined ? kept.kept.say : <Still says="Saving" from={kept.kept.from} />}</span>
      {kept.kept.undo && (
        <button type="button"
          onClick={() => {
            kept.kept!.undo!();
            kept.done();
          }}
        >
          {kept.kept.failed ? nextOf(kept.kept) : "Undo"}
        </button>
      )}
      {kept.kept.failed && (
        <button type="button" aria-label="Close" onClick={kept.done}>
          <X />
        </button>
      )}
    </div>
  );
}

export function SettingsPage({ sections, kept }: { sections: Section[]; kept: ReturnType<typeof useKept> }) {
  const scroller = useRef<HTMLDivElement>(null);
  const nav = useRef<HTMLElement>(null);
  const column = useRef<HTMLDivElement>(null);
  const still = useReducedMotion();
  const { asked: page, go } = usePageAddress();
  /** `?place=settings&item=network` is a link to that section, `item=who.password` to a row in it (`<Setting id>`). Where there's no such row, to the section. */
  const [to, row] = page.place === "settings" ? (page.item ?? "").split(".") : [""];
  const named = sections.some((s) => s.id === to) ? to : "";
  const [at, setAt] = useState(named || sections[0].id);
  /**
   * The one it was brought to, from the list or by a link. It stays where it is when something above it
   * comes later, until somebody moves the page or uses something on it.
   */
  const held = useRef<{ id: string; top: number; row?: string } | null>(null);
  /** Until then only `bring` moves it. The browser would too, and say so as if somebody had. */
  const hold = (it: typeof held.current) => {
    held.current = it;
    scroller.current!.style.overflowAnchor = it ? "none" : "";
  };
  const taken = () => held.current && hold(null);
  /** Somebody's moving the page. What else moves it, as the browser does to show a field, is no reason to mark another. */
  const moving = useRef(false);
  const moves = () => {
    taken();
    moving.current = true;
  };
  /** It came to rest elsewhere: moved by something that isn't a wheel, a finger or a key. */
  const rested = () => {
    const el = scroller.current;
    moving.current = false;
    // A page that was just hidden or reloaded still says that it scrolled or grew. There's nothing to read by then, here and below.
    if (!el || !held.current || Math.abs(held.current.top - el.scrollTop) < 40) return;
    moves();
    look();
    moving.current = false;
  };
  /**
   * The section somebody came to or uses something in, which is the marked one: how far down the view it was,
   * and how far into it the middle of what's seen of it.
   */
  const from = useRef<{ id: string; stood: number; into: number } | null>(null);
  const mark = (id: string, top: number) => {
    const [el, it] = [scroller.current!, section(id)!];
    const middle = (Math.max(it.offsetTop, top + bar()) + Math.min(it.offsetTop + it.offsetHeight, top + el.clientHeight)) / 2;
    from.current = { id, stood: it.offsetTop - top, into: middle - it.offsetTop };
    setAt(id);
  };
  const seen = (it: HTMLElement) => {
    const el = scroller.current!;
    return it.offsetTop < el.scrollTop + el.clientHeight && it.offsetTop + it.offsetHeight >= el.scrollTop + bar();
  };
  const look = () => {
    const el = scroller.current;
    if (!el || held.current) return;
    const was = section(at);
    if (!moving.current && was && seen(was)) return void (from.current?.id === at && mark(at, el.scrollTop));
    // Read at a line that goes from the top of the view to its end as the page does, so the one that's
    // looked at is marked, and each of them once: the first at the top, and the last, however short, at the end.
    // On its way it goes through the one they were in, where that was, so it's left by leaving it.
    const own = from.current && section(from.current.id);
    const max = el.scrollHeight - el.clientHeight;
    const start = own ? Math.max(0, Math.min(max, own.offsetTop - from.current!.stood)) : 0;
    const there = own ? own.offsetTop + Math.max(0, Math.min(own.offsetHeight, from.current!.into)) : bar();
    const past = el.scrollTop - start;
    const line = past < 0 ? bar() + ((there - bar()) * el.scrollTop) / start : there + (past && ((el.scrollHeight - there) * past) / (max - start));
    let now = sections[0].id;
    for (const s of el.querySelectorAll<HTMLElement>("[data-section]")) if (s.offsetTop <= line) now = s.dataset.section!;
    setAt(now);
  };
  /** A section can go again, as one that's only there while something has a problem. */
  const section = (id: string) => scroller.current!.querySelector<HTMLElement>(`[data-section="${id}"]`);
  /** How much of the top the list takes, which is a bar on a phone. */
  const bar = () => (getComputedStyle(nav.current!).display === "flex" ? nav.current!.offsetHeight : 0);
  /** A row somebody was sent to: its button has the focus, once. Nothing is pressed for them. */
  const met = useRef<HTMLElement>(null);
  const meet = (it: HTMLElement) => {
    if (met.current === it) return;
    met.current = it;
    it.dataset.named = "";
    it.querySelector("button")?.focus({ preventScroll: true });
  };
  const bring = (id: string, behavior: ScrollBehavior, row?: string) => {
    const el = scroller.current;
    if (!el) return;
    const to = section(id);
    if (!to) return void taken();
    const line = row && [...to.querySelectorAll<HTMLElement>("[data-item]")].find((it) => it.dataset.item === row);
    // The row is in sight, under its section's name where both fit.
    const least = line ? line.getBoundingClientRect().bottom - el.getBoundingClientRect().top + el.scrollTop + 96 - el.clientHeight : 0;
    const top = Math.min(Math.max(id === sections[0].id ? 0 : to.offsetTop - 24 - bar(), least), Math.max(0, el.scrollHeight - el.clientHeight));
    mark(id, top);
    // On its way there already.
    const going = held.current?.id === id && held.current.top === top && behavior === "auto";
    hold({ id, top, row });
    if (line) meet(line);
    if (going) return;
    if (Math.abs(top - el.scrollTop) < 2) return;
    el.scrollTo({ top, behavior });
  };
  /** The section somebody last used something in, and what. */
  const used = useRef<{ section: HTMLElement; by: EventTarget } | null>(null);
  const uses = (e: SyntheticEvent) => {
    const section = (e.target as Element).closest<HTMLElement>("[data-section]");
    if (!section) return;
    // A window that's come back to gives a field its focus again, wherever the page is by then.
    const again = e.type === "focus" && used.current?.by === e.target && !seen(section);
    used.current = { section, by: e.target };
    if (e.type !== "focus") taken();
    if (held.current || again) return;
    moving.current = false;
    mark(section.dataset.section!, scroller.current!.scrollTop);
  };
  /** What went wrong with it comes into sight, unless they've gone somewhere else since. */
  const show = (wrong: Element) => {
    const el = scroller.current;
    if (!el) return;
    const [at, view] = [wrong, el].map((it) => it.getBoundingClientRect());
    const near = at.top < view.bottom + view.height / 2 && at.bottom > view.top - view.height / 2;
    if (near && !held.current && used.current?.section.contains(wrong)) wrong.scrollIntoView({ block: "nearest", behavior: still ? "auto" : "smooth" });
  };
  const opened = useRef(false);
  useLayoutEffect(() => {
    if (named && (held.current?.id !== named || held.current.row !== row)) bring(named, opened.current && !still ? "smooth" : "auto", row);
    opened.current = true;
  }, [named, row]);
  // Gone with the page itself: a moment later it would still be told of a size, and find nothing there.
  useLayoutEffect(() => {
    const grows = new ResizeObserver(() => held.current && bring(held.current.id, "auto", held.current.row));
    grows.observe(column.current!);
    grows.observe(scroller.current!);
    const alert = '[role="alert"]';
    const comes = new MutationObserver((all) => {
      const added = all.flatMap((m) => [...m.addedNodes]).filter((n) => n instanceof Element);
      const wrong = added.map((n) => (n.matches(alert) ? n : n.querySelector(alert))).find((n) => n);
      if (wrong) show(wrong);
    });
    comes.observe(column.current!, { childList: true, subtree: true });
    // Page Down moves it from wherever the focus is.
    const key = (e: KeyboardEvent) => void (/^(Page|Arrow)(Up|Down)$|^(Home|End| )$/.test(e.key) ? moves() : taken());
    window.addEventListener("keydown", key);
    return () => {
      grows.disconnect();
      comes.disconnect();
      window.removeEventListener("keydown", key);
    };
  }, [still]);
  // The list scrolls too, sideways on a phone and down in a low window: the section you're in stays in sight.
  useEffect(() => {
    const bar = nav.current!;
    const on = bar.querySelector<HTMLElement>("[aria-current]");
    if (on) bar.scrollTo({ left: on.offsetLeft - (bar.clientWidth - on.offsetWidth) / 2, top: on.offsetTop - (bar.clientHeight - on.offsetHeight) / 2, behavior: still ? "auto" : "smooth" });
  }, [at, still]);
  return (
    <div className="ls-frame">
    <div
      className="ls"
      // It only listens: what's pressed is inside, and takes the keyboard itself.
      role="presentation"
      ref={scroller}
      onScroll={look}
      onScrollEnd={rested}
      onWheel={moves}
      onTouchMove={moves}
      // On the page itself it's the scrollbar. A finger that comes down in a section may only be about to move it.
      onPointerDown={(e) => (e.target === e.currentTarget ? moves() : taken())}
      onFocus={uses}
      onClick={uses}
      onInput={uses}
    >
      <nav className="ls-nav" ref={nav} aria-label="Settings">
        {sections.map((s) => (
          <button type="button"
            key={s.id}
            aria-current={at === s.id || undefined}
            data-group={s.group || undefined}
            data-last={s.last || undefined}
            onClick={(e) => {
              go({ item: s.id }, true);
              bring(s.id, still ? "auto" : "smooth");
              // Chosen with the keyboard, which goes on in it.
              if (!e.detail) section(s.id)?.focus({ preventScroll: true });
            }}
          >
            {s.title}
          </button>
        ))}
      </nav>
      <div className="ls-column" ref={column}>
        {sections.map((s) => (
          <section key={s.id} tabIndex={-1} aria-label={s.title} data-section={s.id} data-last={s.last || undefined}>
            <h2>{s.title}</h2>
            {s.children}
          </section>
        ))}
      </div>
    </div>
      <KeptNote kept={kept} />
    </div>
  );
}

/** One setting: what it's called, a sentence when the name isn't enough, its control, and under them what it does. Without a name it's all its section has. */
/** `id`: its link, after its section's: `item=who.password`. */
export function Setting({ id, name, hint, control, children }: { id?: string; name?: ReactNode; hint?: ReactNode; control?: ReactNode; children?: ReactNode }) {
  return (
    <div className="ls-setting" data-item={id}>
      {(name || hint) && (
        <div>
          {name && <strong>{name}</strong>}
          {hint && <p>{hint}</p>}
        </div>
      )}
      {control && <div className="ls-control">{control}</div>}
      {children && <div className="ls-more">{children}</div>}
    </div>
  );
}

/** What a question can do along with it, each with a tick and what it means. */
export function Ticks({ children }: { children: ReactNode }) {
  return <div className="ls-ticks">{children}</div>;
}
export function Tick({ name, on, set, children }: { name: string; on: boolean; set: (on: boolean) => void; children: ReactNode }) {
  return (
    <label>
      <input type="checkbox" checked={on} onChange={(e) => set(e.target.checked)} />
      <span>
        <b>{name}</b>
        <span>{children}</span>
      </span>
    </label>
  );
}

/** Two or three ways it can be, all in sight. */
export function Choice<T extends string>({ value, options, onChange, label }: { value: T; options: readonly (readonly [T, string])[]; onChange: (v: T) => void; label: string }) {
  /** The arrows go through them. Each works at once, so it's chosen with Space or Enter. */
  const arrows = (e: Pressed<HTMLElement>) => {
    const by = e.key === "ArrowRight" || e.key === "ArrowDown" ? 1 : e.key === "ArrowLeft" || e.key === "ArrowUp" ? -1 : 0;
    if (!by) return;
    e.preventDefault();
    const all = [...e.currentTarget.querySelectorAll<HTMLElement>("[role=radio]")];
    all[(all.indexOf(e.target as HTMLElement) + by + all.length) % all.length]?.focus();
  };
  return (
    <div className="ls-choice" role="radiogroup" aria-label={label} onKeyDown={arrows}>
      {options.map(([v, text]) => (
        <button type="button" key={v} role="radio" aria-checked={v === value} onClick={() => v !== value && onChange(v)}>
          {text}
        </button>
      ))}
    </div>
  );
}

/** One of several, from a menu. `plain` is for one inside a line. `next`: what has the focus once one was chosen, where that's typed next. */
export function Pick<T extends string | number>({ value, options, onChange, label, plain, next }: { value: T; options: readonly (readonly [T, ReactNode])[]; onChange: (v: T) => void; label: string; plain?: boolean; next?: () => HTMLElement | null }) {
  const chose = useRef(false);
  return (
    <Menu>
      <MenuTrigger className="ls-pick" data-plain={plain || undefined} aria-label={label}>
        {options.find(([v]) => v === value)?.[1] ?? value}
        <ChevronDown />
      </MenuTrigger>
      <MenuPopup align="end" finalFocus={next && (() => (chose.current ? ((chose.current = false), next()) : true))}>
        {options.map(([v, text]) => (
          <MenuItem key={v} onClick={() => v !== value && ((chose.current = true), onChange(v))}>
            {text}
            {v === value && <Check className="ml-auto" />}
          </MenuItem>
        ))}
      </MenuPopup>
    </Menu>
  );
}

/** Things of a kind, a line each. */
export function Lines({ children }: { children: ReactNode }) {
  return <ul className="ls-lines">{children}</ul>;
}
export function Line({ children, remove, label }: { children: ReactNode; remove?: () => void; label?: string }) {
  return (
    <li className="ls-line">
      {children}
      {remove && (
        // The next one has the focus then (`useFocusRescue`): a key that's held down doesn't take it away too.
        <button type="button" className="ls-remove" aria-label={label ?? "Remove"} title={label ?? "Remove"} onClick={remove} onKeyDown={(e) => e.repeat && e.preventDefault()}>
          <X />
        </button>
      )}
    </li>
  );
}
export function AddButton({ children, onClick, autoFocus, ref }: { children: ReactNode; autoFocus?: boolean; ref?: Ref<HTMLButtonElement>; onClick: (e: React.MouseEvent<HTMLButtonElement>) => void }) {
  return (
    <button type="button" className="ls-add" autoFocus={autoFocus} ref={ref} onClick={onClick}>
      <Plus />
      {children}
    </button>
  );
}
/**
 * Adds a line that's a name: typed where it will be. `check` says what's wrong with it. What the server
 * refuses comes back to be changed, with why, when `add` saves it with `useKept().save`.
 */
export function AddLine({ children, hint, add, check }: { children: ReactNode; hint: string; /** `false` once somebody said no to what it asked: then what was typed is still there. */ add: (v: string) => void | Promise<void | false>; check?: (v: string) => string | undefined }) {
  const [typing, type] = useState<{ was?: string; wrong?: string }>();
  const [button, field] = [useRef<HTMLButtonElement>(null), useRef<HTMLInputElement>(null)];
  /** Somebody's here, so what comes next has the focus. */
  const on = useRef(false);
  const why = useId();
  const close = () => {
    on.current = true;
    type(undefined);
  };
  const refused = (was: string, { why: wrong, look }: Refusal) => {
    // This is gone, or another one is being typed, or nobody knows whether it's there: that's no word to change.
    if (!button.current || look) return false;
    on.current = [document.body, button.current].includes(document.activeElement as HTMLElement);
    // One sentence under a field has no full stop, as those `check` says.
    type({ was, wrong: /[.!?] /.test(wrong) ? wrong : wrong.replace(/\.$/, "") });
    return true;
  };
  if (!typing)
    return (
      <AddButton
        ref={button}
        autoFocus={on.current}
        onClick={() => {
          on.current = true;
          type({});
        }}
      >
        {children}
      </AddButton>
    );
  const { was, wrong } = typing;
  return (
    <form
      className="ls-typing"
      onSubmit={(e) => {
        e.preventDefault();
        const v = (new FormData(e.currentTarget).get("v") as string).trim();
        const no = v ? check?.(v) : undefined;
        if (no) {
          type({ was, wrong: no });
          return field.current!.focus();
        }
        close();
        if (v)
          heard(
            (it) => refused(v, it),
            () =>
              void Promise.resolve(add(v)).then((done) => {
                if (done !== false || !button.current) return;
                on.current = true;
                type({ was: v });
              }),
          );
      }}
      onKeyDown={(e) => {
        if (e.key !== "Escape") return;
        e.preventDefault();
        e.stopPropagation();
        close();
      }}
    >
      <input name="v" ref={field} autoFocus={on.current} defaultValue={was} placeholder={hint} aria-label={hint} aria-invalid={!!wrong} aria-describedby={wrong ? why : undefined} autoComplete="off" spellCheck={false} onChange={() => wrong && type({ was })} />
      <button className="ls-button">Add</button>
      <button className="ls-button" data-quiet type="button" onClick={close}>
        Cancel
      </button>
      {wrong && (
        <p id={why} role="alert">
          {wrong}
        </p>
      )}
    </form>
  );
}

/** What's rarely needed, under one line. `asked`: open from the start, because a link names it. */
export function Folded({ title, says, asked = false, children }: { title: string; says?: ReactNode; asked?: boolean; children: ReactNode }) {
  const [open, setOpen] = useState(asked);
  return (
    <div className="ls-folded" data-open={open || undefined}>
      <button type="button" aria-expanded={open} onClick={() => setOpen(!open)}>
        <ChevronRight />
        {title}
        {!open && says != null && <span>{says}</span>}
      </button>
      {open && <div>{children}</div>}
    </div>
  );
}

/** How much of a limit is used. */
export function Meter({ part }: { part: number }) {
  return (
    <span className="ls-meter" data-close={part >= 0.9 || undefined}>
      <i style={{ transform: `scaleX(${Math.min(1, part)})` }} />
    </span>
  );
}

/** A limit in its unit, typed in place. Empty is no limit. What isn't certain is asked, and nothing is saved until then. */
export function Amount({ value, unit, label, none = "No limit", onChange }: { value: number | null; unit: string; label: string; none?: string; onChange: (v: number | null) => void }) {
  const here = useRef<HTMLInputElement>(null);
  const id = useId();
  const [asks, set] = useState<{ of: number | null; what: string | number[] }>();
  // It was changed elsewhere since: the field has that now.
  const what = asks?.of === value ? asks.what : undefined;
  const said = (n: number) => (unit.startsWith("$") ? "$" : "") + n.toLocaleString("en-US", { maximumFractionDigits: 6 });
  const say = (el: HTMLInputElement, what?: string | number[]) => {
    set(what ? { of: value, what } : undefined);
    // A form it's in isn't sent with what it was before.
    el.setCustomValidity(typeof what === "object" ? `Did you mean ${what.map(said).join(" or ")}?` : (what ?? ""));
  };
  const put = (el: HTMLInputElement, n: number | null) => {
    say(el);
    el.value = n === null ? "" : String(n);
    if (n !== value) onChange(n);
  };
  /** Saves it, or says why not. */
  const save = (el: HTMLInputElement) => {
    const typed = readAmount(el.value, unit);
    if ("maybe" in typed) say(el, typed.maybe.length ? typed.maybe : "Only a number, like 250");
    else if (typed.is === 0) say(el, "It has to be more than 0" + (none && none !== "0" ? `. Empty is "${none}"` : ""));
    else put(el, typed.is);
  };
  // Whoever saved it with a key is still in it: the next Escape would leave the page otherwise.
  const stay = () => requestAnimationFrame(() => document.activeElement === document.body && here.current?.focus({ preventScroll: true }));
  return (
    <span className="ls-typed" data-asks={what !== undefined || undefined}>
      <label className="ls-amount">
        <input
          key={String(value)}
          ref={here}
          defaultValue={value ?? ""}
          placeholder={none}
          aria-label={label}
          aria-invalid={what !== undefined || undefined}
          aria-describedby={what === undefined ? undefined : id}
          inputMode="decimal"
          autoComplete="off"
          onInput={(e) => what !== undefined && say(e.currentTarget)}
          onBlur={(e) => save(e.currentTarget)}
          onKeyDown={(e) => {
            const el = e.currentTarget;
            if (e.key === "Enter") {
              // Leaving it saves it.
              if ("maybe" in readAmount(el.value, unit)) e.preventDefault(), save(el);
              else el.blur(), stay();
            }
            if (e.key !== "Escape") return;
            e.preventDefault();
            e.stopPropagation();
            el.value = value == null ? "" : String(value);
            el.blur();
          }}
        />
        <span>{unit}</span>
      </label>
      {what !== undefined && (
        <small id={id} role="alert">
          {typeof what === "string"
            ? what
            : [
                "Did you mean ",
                ...what.flatMap((n, i) => [
                  i ? " or " : "",
                  <button key={n} type="button" onClick={() => (put(here.current!, n), stay())}>
                    {said(n)}
                  </button>,
                ]),
                "?",
              ]}
        </small>
      )}
    </span>
  );
}

type TextField = {
  value: string;
  /** Saves it: on Enter, or when it's left. Escape puts back what was there. */
  save: (value: string) => void;
  name: string;
  placeholder?: string;
  /** What's wrong with it, or nothing. Asked before it's saved. */
  wrong?: (value: string) => string | undefined;
  /** Words, not a path, a command or an address. */
  words?: boolean;
};
/** A line of text somebody types, as a path or a command. */
export function TextField({ value, save, name, placeholder, wrong, words }: TextField) {
  const [typed, set] = useState<string>();
  const [why, say] = useState<string>();
  const id = useId();
  // Somebody else saved another text while this one was typed: neither goes over the other unseen.
  const from = useRef(value);
  if (typed === undefined) from.current = value;
  const theirs = typed !== undefined && from.current !== value && typed.trim() !== value;
  const back = () => {
    set(undefined);
    say(undefined);
  };
  const done = (sure = false) => {
    const next = typed?.trim();
    if (next === undefined || next === value) return back();
    if (theirs && !sure) return;
    const no = wrong?.(next);
    if (no) return say(no);
    back();
    save(next);
  };
  return (
    <span className="ls-field">
      <input
        className="ls-text"
        data-words={words || undefined}
        value={typed ?? value}
        onChange={(e) => {
          set(e.target.value);
          say(undefined);
        }}
        onBlur={() => done()}
        onKeyDown={(e) => {
          if (e.key === "Enter") done(true);
          if (e.key !== "Escape" || typed === undefined) return;
          e.preventDefault();
          e.stopPropagation();
          back();
        }}
        aria-label={name}
        aria-invalid={!!why}
        aria-describedby={why ? id : undefined}
        placeholder={placeholder}
        autoComplete="off"
        spellCheck={false}
      />
      {why && <small id={id}>{why}</small>}
      {theirs && !why && (
        <small data-theirs role="status">
          Somebody else {value ? `made this “${value}”` : "emptied this"} while you were typing. Enter keeps yours.{" "}
          <button type="button" onClick={back}>
            Take theirs
          </button>
        </small>
      )}
    </span>
  );
}

type Delete = {
  name: string;
  /** "Delete database". */
  what: string;
  /** What goes with it. */
  says: ReactNode;
  /** Under that sentence: who else notices, a row each. */
  also?: ReactNode;
  /** How long it can be brought back, as "7 days"; for good when left out. */
  back?: string;
  /** The button that does it, where "Delete" isn't the word. */
  verb?: string;
  done: () => void | Promise<unknown>;
};
/** Takes everything with it, so its name has to be typed. */
export function DeleteForGood({ name, what, says, also, back, verb = "Delete", done }: Delete) {
  const [asking, setAsking] = useState(false);
  const [typed, setTyped] = useState("");
  const [busy, setBusy] = useState(false);
  const [wrong, setWrong] = useState("");
  const field = useId();
  return (
    <Setting
      name={`${verb} ${name}`}
      hint={
        <>
          {says} {back ? `You can bring it back for ${back}.` : "This can't be undone."}
          {also}
        </>
      }
      control={
        !asking && (
          <button type="button" className="ls-button" data-danger onClick={() => setAsking(true)}>
            {verb} {what}
          </button>
        )
      }
    >
      {asking && (
        <form
          className="ls-typing"
          onSubmit={async (e) => {
            e.preventDefault();
            if (typed !== name || busy) return;
            setBusy(true);
            setWrong("");
            try {
              await done();
            } catch (e) {
              setWrong(`${name} is still here. ${sentence(inWords(errorText(e)))}`);
            }
            setBusy(false);
          }}
          onKeyDown={(e) => {
            if (e.key !== "Escape") return;
            e.preventDefault();
            e.stopPropagation();
            setAsking(false);
          }}
        >
          <input autoFocus value={typed} onChange={(e) => setTyped(e.target.value)} placeholder={`Type ${name}`} aria-label={`Type ${name} to confirm`} aria-invalid={!!wrong} aria-describedby={wrong ? field : undefined} autoComplete="off" spellCheck={false} />
          <button className="ls-button" data-danger disabled={typed !== name || busy}>
            {busy ? "One moment…" : back ? verb : `${verb} for good`}
          </button>
          <button className="ls-button" data-quiet type="button" disabled={busy} onClick={() => setAsking(false)}>
            Keep it
          </button>
          {wrong && (
            <p id={field} role="alert">
              {wrong}
            </p>
          )}
        </form>
      )}
    </Setting>
  );
}
