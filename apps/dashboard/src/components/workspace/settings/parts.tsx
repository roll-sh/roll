import { useEffect, useLayoutEffect, useRef, useState, type ReactNode } from "react";
import { Check, ChevronDown, ChevronRight, Copy } from "lucide-react";
import { Menu, MenuCheckboxItem, MenuPopup, MenuSeparator, MenuTrigger } from "@/components/agents/ui/menu";
import { useSession } from "@/lib/accounts-session";
import { copySecret } from "@/lib/clipboard";
import type { Service } from "@/lib/apps-api";
import type { WorkspaceProject } from "@/lib/workspace-api";
import { Refused, Setting, type useKept } from "../../resource/settings";
import { Is, useWait } from "../../resource/service/settings-parts";
import { envName, sentence } from "../../resource/service/words";
import { useCopied } from "../../resource/top-row";
import { appsOf, inOrder } from "../environments";
import { useProjectPeople } from "../team/people";
import { few } from "./words";

/** That there's none (a 404) is an answer too. */
export const orNone = (e: unknown): null => {
  if ((e as { status?: number }).status === 404) return null;
  throw e;
};

/** Whether it has been on screen. What takes a request for every app is only asked for then: all sections are there from the start. */
export function useSeen(ref: { current: Element | null }): boolean {
  const [seen, set] = useState(false);
  useEffect(() => {
    if (seen || !ref.current) return;
    if (!window.IntersectionObserver) return set(true);
    const look = new IntersectionObserver((all) => all.some((e) => e.isIntersecting) && set(true));
    look.observe(ref.current);
    return () => look.disconnect();
  });
  return seen;
}

/** What every section of a project's settings is given. */
export type Of = {
  project: WorkspaceProject;
  /** An admin's here: whoever isn't sees how things are, and nothing to change them with. */
  may: boolean;
  kept: ReturnType<typeof useKept>;
};

/** Something to copy, which is also the button that does. `shown`: what stands there of one that's too long. */
export function CopyText({ text, shown = text, what = text }: { text: string; shown?: string; what?: string }) {
  const [copied, copy] = useCopied();
  return (
    <button type="button" className="ps-copy" title="Copy" aria-label={copied ? "Copied" : `Copy ${what}`} data-copied={copied || undefined} onClick={() => copy(text)}>
      {shown}
      {copied ? <Check /> : <Copy />}
    </button>
  );
}

type Told = readonly [what: string, text: ReactNode];
/** What somebody has to know, by what it's about. What there's nothing to say about is left out. */
export const Tells = ({ rows }: { rows: readonly Told[] }) => (
  <dl className="ps-tells">
    {rows.map(
      ([what, text]) =>
        text && (
          <div key={what}>
            <dt>{what}</dt>
            <dd>{text}</dd>
          </div>
        ),
    )}
  </dl>
);

type AsksProps = { label: string; rows: readonly Told[]; children?: ReactNode; verb: string; /** It ends something people use. */ ends?: boolean; run: () => Promise<unknown>; close: () => void };
/** What will happen, and the button that does it, under the setting it was asked for at. Escape closes it and nothing else. */
export function Asks({ label, rows, children, verb, ends, run, close }: AsksProps) {
  const here = useRef<HTMLDivElement>(null);
  const wait = useWait();
  // The button that opened it is gone.
  useEffect(() => {
    here.current!.focus({ preventScroll: true });
    here.current!.scrollIntoView?.({ block: "nearest", behavior: matchMedia("(prefers-reduced-motion: reduce)").matches ? "auto" : "smooth" });
  }, []);
  return (
    <div
      className="ps-asks"
      role="group"
      aria-label={label}
      tabIndex={-1}
      ref={here}
      onKeyDown={(e) => {
        if (e.key !== "Escape") return;
        e.preventDefault();
        e.stopPropagation();
        close();
      }}
    >
      <Tells rows={rows} />
      {children}
      {wait.no && <Refused {...wait.no} />}
      <div>
        {/* It keeps the focus, so it isn't disabled. */}
        <button type="button" className="ls-button" data-danger={ends || undefined} aria-busy={wait.busy} onClick={() => wait.busy || void wait.run(run)}>
          {wait.busy ? "One moment…" : verb}
        </button>
        <button type="button" className="ls-button" data-quiet onClick={close}>
          Cancel
        </button>
      </div>
    </div>
  );
}

/** Who did something, in a sentence. */
export function useWho(project: WorkspaceProject) {
  const session = useSession();
  const me = session.status === "signed_in" ? session.user.id : undefined;
  const { people } = useProjectPeople(project);
  return (id: string) => {
    if (id === me) return "you";
    if (id === "operator") return "an admin of roll";
    if (id.startsWith("token:")) return `the token ${id.slice(6)}`;
    return people?.find((p) => p.user === id)?.handle ?? (id.startsWith("usr_") ? (people ? `somebody who isn't in ${project.name}` : "somebody") : id);
  };
}

/** One of several, with what's set for it under its name. */
export function Place({ name, says, open, toggle, children }: { name: string; says: ReactNode; open: boolean; toggle: () => void; children: ReactNode }) {
  const here = useRef<HTMLDivElement>(null);
  const used = useRef(false);
  // Taken away by somebody who used it, the focus would be nowhere: it goes to the one beside it, or to the button that adds one, once the question that was asked is gone too.
  useLayoutEffect(() => {
    const it = here.current!;
    return () => {
      const next = (it.nextElementSibling ?? it.previousElementSibling)?.querySelector("button") ?? it.closest(".ls-more")?.querySelector<HTMLElement>(":scope > .ls-add");
      if (used.current) setTimeout(() => document.activeElement === document.body && next?.focus({ preventScroll: true }), 300);
    };
  }, []);
  return (
    <div className="ls-folded" data-open={open || undefined} ref={here} onFocus={() => void (used.current = true)}>
      <button type="button" aria-expanded={open} onClick={toggle}>
        <ChevronRight />
        {name}
        {!open && <span>{says}</span>}
      </button>
      {open && <div>{children}</div>}
    </div>
  );
}

/** Which of them, by name. */
export const names = (on: readonly string[], of: readonly (readonly [string, string])[], every: string) => (on.length ? few(on.map((v) => of.find(([x]) => x === v)?.[1] ?? "one that's gone"), 1) : every);

type SeveralProps<T extends string> = {
  label: string;
  /** What the first line is called, which stands for all of them. */
  every: string;
  of: readonly (readonly [T, string])[];
  on: readonly T[];
  says: (on: readonly T[]) => string;
  /** All of them is each ticked. Otherwise it's none: what comes later counts too. */
  all?: boolean;
  /** One has to stay, as nothing else is left. */
  stays?: boolean;
  plain?: boolean;
  save: (on: T[]) => void;
};
/** Several of a few, in a menu. What's ticked is kept once it closes, so one look is one change. */
export function Several<T extends string>({ label, every, of, on, says, all, stays, plain, save }: SeveralProps<T>) {
  const [ticked, tick] = useState<readonly T[]>();
  const now = ticked ?? on;
  const full = all ? now.length === of.length : !now.length;
  return (
    <Menu
      onOpenChange={(open) => {
        if (open) return tick(on);
        if (ticked && (ticked.length !== on.length || ticked.some((v) => !on.includes(v)))) save([...ticked]);
        tick(undefined);
      }}
    >
      <MenuTrigger className="ls-pick" data-plain={plain || undefined} aria-label={`${label}: ${says(now)}`}>
        {says(now)}
        <ChevronDown />
      </MenuTrigger>
      <MenuPopup align="end">
        {(of.length > 2 || !all) && (
          <>
            <MenuCheckboxItem checked={full} disabled={full && (stays || !all)} onCheckedChange={(yes) => tick(all && yes ? of.map(([v]) => v) : [])}>
              {every}
            </MenuCheckboxItem>
            <MenuSeparator />
          </>
        )}
        {of.map(([v, text]) => (
          <MenuCheckboxItem key={v} checked={now.includes(v)} disabled={stays && now.length === 1 && now[0] === v} onCheckedChange={(yes) => tick(yes ? of.map(([x]) => x).filter((x) => x === v || now.includes(x)) : now.filter((x) => x !== v))}>
            {text}
          </MenuCheckboxItem>
        ))}
      </MenuPopup>
    </Menu>
  );
}

type Filter = { services: string[]; environments: string[] };
type FromProps = { may: boolean; services: readonly Service[]; /** As it is: none is all of them. */ on: Filter; save: (to: Partial<Filter>) => void };
/** Which apps and environments something is about. Nothing where there's only one of each. */
export function From({ may, services, on, save }: FromProps) {
  const own = appsOf(services);
  const apps = own.map((s) => [s.id, s.name] as const);
  const envs = inOrder([...own.flatMap((s) => s.environments.filter((e) => !e.ephemeral).map((e) => e.name)), ...on.environments]).map((e) => [e, envName(e)] as const);
  if (apps.length < 2 && envs.length < 2 && !on.services.length && !on.environments.length) return null;
  return (
    <Setting
      name="From"
      control={
        may ? (
          <>
            <Several label="Which apps" every="Every app" of={apps} on={on.services} says={(now) => names(now, apps, "Every app")} save={(services) => save({ services })} />
            <Several label="Which environments" every="Every environment" of={envs} on={on.environments} says={(now) => names(now, envs, "Every environment")} save={(environments) => save({ environments })} />
          </>
        ) : (
          <Is>{`${names(on.services, apps, "Every app")}, ${names(on.environments, envs, "every environment")}`}</Is>
        )
      }
    />
  );
}

/** Why something that was sent didn't arrive. */
export const wentWrong = ({ code, error }: { code: number | null; error: string | null }) => sentence(code ? `it answered ${code}` : (error ?? "nothing answered"));

/** A secret that is only shown now, under whose it is and what for. */
export function Once({ children, value, done }: { children: ReactNode; value: string; done: () => void }) {
  const [copied, set] = useState(false);
  const here = useRef<HTMLDivElement>(null);
  useEffect(() => void here.current!.scrollIntoView?.({ block: "nearest" }), []);
  return (
    <div className="ps-once" role="status" ref={here}>
      <p>{children} It's only shown now.</p>
      <code>{value}</code>
      <div>
        <button type="button" className="ls-button" onClick={() => void copySecret(value).then(() => set(true), () => {})}>
          {copied ? <Check /> : <Copy />}
          {copied ? "Copied" : "Copy"}
        </button>
        <button type="button" className="ls-button" data-quiet onClick={done}>
          Done
        </button>
      </div>
    </div>
  );
}
