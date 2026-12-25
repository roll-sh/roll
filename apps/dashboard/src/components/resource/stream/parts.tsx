import { useEffect, useRef, useState, type ComponentProps, type KeyboardEvent, type ReactNode } from "react";
import { ChevronRight, Eye, EyeOff, Search } from "lucide-react";
import { useReducedMotion } from "@roll/brand";
import { useProjectPeople } from "@/components/workspace/team";
import { useKnown, type Heard } from "@/lib/known";
import { ApiError } from "@/lib/roll-api";
import { canDo, workspaceApi, type ProjectCan } from "@/lib/workspace-api";
import { usePageAddress, type Change } from "../address";
import { useCovered } from "../covered";
import { useHere } from "../here";
import { useOpenCard } from "../open";
import { AskAdmins } from "../people";
import { Lines, Line, Setting } from "../settings";
import { Heard as Hears, Say } from "../states";
import { useReach, WhoCan } from "../who-can";
// Its copy button looks like nothing without it, where the project has no database.
import "../postgres/postgres.css";
import "./flow.css";
import { dated, whyOf } from "./words";

/** What a stream's page and a queue host's are both made of. */

/** Gives the keyboard to what stands where the pressed link or button was, once that's hidden or gone. Not to what came with the address. */
export function takesOver(to: HTMLElement | null) {
  const by = document.activeElement;
  if (navigator.userActivation?.hasBeenActive && (by === document.body || !by?.checkVisibility())) to?.focus({ preventScroll: true });
}

/** What this person may do with the open card, as rolld says it for the card itself. Not known yet is a no. */
export function useMay() {
  const { card, project, can } = useOpenCard();
  const path = `/v1/workspace/projects/${encodeURIComponent(project.id)}/can`;
  const { value } = useKnown<ProjectCan>(project.id ? path : null, { every: 60_000, read: () => workspaceApi.can(project.id) });
  // Of something in no project the frame knows.
  if (!project.id) return { known: true, change: can.change, remove: can.manage, contents: can.contents, manage: can.manage, keys: can.manage && can.contents };
  // The frame knows an owner by their role where rolld doesn't say it for this card.
  const own = !value?.resources[card.key];
  const may = (action: Parameters<typeof canDo>[3]) => (own ? can.manage : canDo(value, card.key, undefined, action) === "yes");
  return {
    /** The answer is there, so what isn't offered isn't theirs. */
    known: !!value || can.manage,
    change: may("write"),
    /** Deletes, empties, and moves a group. */
    remove: may("delete"),
    contents: may("reveal"),
    /** Its keys, logins and rules. A new one is shown once, which takes the right to see it too. */
    manage: may("admin"),
    keys: may("admin") && may("reveal"),
  };
}
/** Who may open what's in it. Until a role in a project counts for this kind, rolld says so, and naming people by their role would be wrong. */
export function Openers({ kind, others }: { /** "streams" */ kind: string; others: string }) {
  const { value } = useReach("reveal");
  if (!value?.people) return <WhoCan name="Open its messages" others={others} />;
  return (
    <Setting name="Open its messages">
      <Lines>
        <Line>
          <span data-wide>For now only the people who run this roll can open {kind}. A role in the project doesn&apos;t change that.</span>
        </Line>
      </Lines>
    </Setting>
  );
}
/** Who made a key or a login, and when: "Made by lee, 3 December". From before that was kept only what's known. */
export function useMaker() {
  const { project } = useOpenCard();
  const { people } = useProjectPeople(project);
  return (by?: string | null, ms?: number | null) => {
    const who = by && (by.startsWith("token:") ? "a key to roll" : people && (people.find((p) => p.user === by)?.handle ?? "somebody outside the project"));
    return [who ? `Made by ${who}` : ms ? "Made" : "", ms && dated(ms)].filter(Boolean).join(who ? ", " : " ");
  };
}
/** In the place of what somebody may not do, once that's known. */
export function NotYours({ children }: { /** "open messages" */ children: string }) {
  const { known } = useMay();
  if (!known) return null;
  return (
    <p className="fl-quiet">
      You can&apos;t {children} here. <AskAdmins />
    </p>
  );
}

/** A link to somewhere on this page that a click follows at once. */
export function To({ change, children, ...rest }: { change: Change } & Omit<ComponentProps<"a">, "href" | "onClick">) {
  const { go, link } = usePageAddress();
  return (
    <a
      {...rest}
      href={link(change)}
      onClick={(e) => {
        if (e.metaKey || e.ctrlKey || e.shiftKey) return;
        e.preventDefault();
        go(change);
      }}
    >
      {children}
    </a>
  );
}
export const Title = ({ name, count, children, all }: { name: string; count?: string; all?: Change; children?: ReactNode }) => (
  <div className="fl-title">
    <h2>
      {name}
      {count && <small>{count}</small>}
    </h2>
    {children}
    {all && (
      <To className="rp-place" change={all}>
        All
        <ChevronRight />
      </To>
    )}
  </div>
);
export const Quiet = ({ children, bad }: { children: ReactNode; bad?: boolean }) => (
  <p className="fl-quiet" data-bad={bad ? "" : undefined} role={bad ? "alert" : undefined}>
    {children}
  </p>
);
/** What's from before it was moved here: keys, or logins. */
export const Came = ({ children }: { children: ReactNode }) => <p className="fl-quiet fl-came">{children}</p>;
export const Fact = ({ name, children }: { name: string; children: ReactNode }) => (
  <div>
    <dt>{name}</dt>
    <dd>{children}</dd>
  </div>
);

/** A field to look for something. Escape empties it before it closes anything. */
export function Find({ value, set, label }: { value: string; set: (v: string) => void; label: string }) {
  return (
    <label className="fl-find">
      <Search />
      <input
        value={value}
        onChange={(e) => set(e.target.value)}
        onKeyDown={(e) => {
          if (e.key !== "Escape" || !value) return;
          e.preventDefault();
          e.stopPropagation();
          set("");
        }}
        placeholder={label}
        aria-label={label}
        autoComplete="off"
        spellCheck={false}
      />
    </label>
  );
}

export type Row = { id: string; name: ReactNode; under?: ReactNode; end?: ReactNode; bad?: boolean };
type Split = {
  rows: readonly Row[];
  /** The open one, as the address has it. */
  at?: string;
  /** "topic": also what's asked for. */
  what: string;
  /** Over the list: its field, and what narrows it. */
  head: ReactNode;
  /** Where the list would be when there's nothing in it. */
  none: ReactNode;
  children?: ReactNode;
};
/**
 * A list, and next to it the one that's open: hundreds of them stay one press away. The arrows go through
 * the list. Where there's room for only one of the two, it's the one that was asked for.
 */
export function Split({ rows, at, what, head, none, children }: Split) {
  const { go, link } = usePageAddress();
  const list = useRef<HTMLUListElement>(null);
  useEffect(() => {
    const row = list.current?.querySelector<HTMLElement>("[aria-current]");
    row?.scrollIntoView({ block: "nearest" });
    takesOver(row ?? null);
  }, [at]);
  const move = (e: KeyboardEvent) => {
    const by = { ArrowDown: 1, ArrowUp: -1 }[e.key];
    if (!by) return;
    e.preventDefault();
    const all = [...list.current!.querySelectorAll<HTMLAnchorElement>("a")];
    const to = all[Math.max(0, Math.min(all.length - 1, all.indexOf(document.activeElement as HTMLAnchorElement) + by))];
    to?.focus();
    to?.click();
  };
  return (
    <div className="fl-split" data-open={at ? "" : undefined}>
      <div className="fl-list">
        <div className="fl-head">{head}</div>
        {rows.length ? (
          <ul ref={list} onKeyDown={move} aria-label={what}>
            {rows.map((r) => (
              <li key={r.id}>
                <a
                  href={link({ item: r.id })}
                  aria-current={r.id === at || undefined}
                  onClick={(e) => {
                    if (e.metaKey || e.ctrlKey || e.shiftKey) return;
                    e.preventDefault();
                    // Going through a list isn't a step for Back each time.
                    go({ item: r.id }, !!at);
                  }}
                >
                  <span>
                    <strong>{r.name}</strong>
                    {r.under && <small>{r.under}</small>}
                  </span>
                  <em data-bad={r.bad ? "" : undefined}>{r.end}</em>
                </a>
              </li>
            ))}
          </ul>
        ) : (
          <div className="fl-none">{none}</div>
        )}
      </div>
      <div className="fl-one">{children}</div>
    </div>
  );
}

/** The open one of a list. An app, or somebody else, can delete it at any time, and an old link still names it. */
export function One<T>({ what, name, of, children }: { /** "queue" */ what: string; name: string; of: Heard<T>; children: (v: T) => ReactNode }) {
  if (of.error instanceof ApiError && of.error.status === 404) return <Say title={`There's no ${what} called ${name}`}>It was deleted, or never made.</Say>;
  return (
    <Hears of={of} what={name}>
      {children}
    </Hears>
  );
}

/** The first of a list is open where nobody asked for one, but not on a phone, where it would cover the list. */
export function useWide() {
  const [wide, set] = useState(() => typeof window === "undefined" || window.matchMedia("(min-width: 900px)").matches);
  useEffect(() => {
    const q = window.matchMedia("(min-width: 900px)");
    const hear = () => set(q.matches);
    q.addEventListener("change", hear);
    return () => q.removeEventListener("change", hear);
  }, []);
  return wide;
}

export const upper = (s: string) => s.charAt(0).toUpperCase() + s.slice(1);

/** For what's shown once under a long list: it's seen without looking for it. */
export const inSight = (el: HTMLElement | null) => el?.scrollIntoView({ block: "center", behavior: window.matchMedia("(prefers-reduced-motion: reduce)").matches ? "auto" : "smooth" });

/** Does one thing at a time, and says beside it what didn't happen. */
export function useDo() {
  const [busy, work] = useState("");
  const [wrong, say] = useState("");
  const run = async (key: string, not: string, does: () => Promise<unknown>) => {
    work(key);
    say("");
    try {
      await does();
      return true;
    } catch (e) {
      say(`${not}. ${whyOf(e)}`);
      return false;
    } finally {
      work("");
    }
  };
  return { busy, wrong, run };
}

/** Command and Enter in a field of many lines is a press on its form's own button, which may be off. */
export const sendsForm = (e: KeyboardEvent<HTMLTextAreaElement>) => {
  if (e.key === "Enter" && (e.metaKey || e.ctrlKey)) e.currentTarget.form!.querySelector<HTMLButtonElement>("[type=submit]")!.click();
};

/** What's rarely needed, at the end of a page. One that opens comes into sight. */
export function Folds({ children }: { children: ReactNode }) {
  const still = useReducedMotion();
  const box = useRef<HTMLDivElement>(null);
  useEffect(() => {
    const bring = (e: Event) => {
      const fold = (e.target as Element).closest("[aria-expanded]")?.parentElement;
      requestAnimationFrame(() => fold?.scrollIntoView({ block: "nearest", behavior: still ? "auto" : "smooth" }));
    };
    const el = box.current!;
    el.addEventListener("click", bring);
    return () => el.removeEventListener("click", bring);
  }, [still]);
  return (
    <div className="fl-folds" ref={box}>
      {children}
    </div>
  );
}

/** What's opened is in this component only, and gone when somebody looks at something else. */
export function useOpened<T>() {
  const [has, set] = useState<T>();
  useHere(() => set(undefined));
  return [has, set] as const;
}
/** Why nothing was opened, by the server's answer: only a real no says so, and only then isn't it worth another try. `writes` is whether this server is known to write down who opens them (its list was read). */
export const notOpened = (status: number | undefined, why = "", writes = false) =>
  status === 403 ? "You may not open these." : status === 401 ? "You're signed out, so they couldn't be loaded." : status === 503 && writes ? "roll couldn't write down that you opened them, so nothing was opened." : `They couldn't be loaded. ${why}`.trim();
/** A key, a value or a body as people read it. */
export const wholeOf = (v: unknown) => {
  if (v === null || v === undefined) return "";
  if (typeof v !== "string") return JSON.stringify(v, null, 2);
  if (!/^\s*[[{]/.test(v)) return v;
  try {
    return JSON.stringify(JSON.parse(v), null, 2);
  } catch {
    return v;
  }
};
/** The same on one line. */
export const lineOf = (v: unknown) => (v === null || v === undefined ? "" : (typeof v === "string" ? v : JSON.stringify(v)).slice(0, 400));

/** A new password or secret, covered until somebody wants to see it. It can be copied without that. */
export function Once({ value, what }: { value: string; what: string }) {
  const [shown, show] = useState(false);
  useCovered(shown, () => show(false));
  return (
    <div className="fl-once">
      <code>{shown ? value : "•".repeat(16)}</code>
      <button type="button" className="rp-place" onClick={() => show(!shown)}>
        {shown ? <EyeOff /> : <Eye />}
        {shown ? `Hide ${what}` : `Show ${what}`}
      </button>
    </div>
  );
}
