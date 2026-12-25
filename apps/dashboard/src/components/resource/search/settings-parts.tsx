import { useState, type ComponentProps, type ReactNode } from "react";
import { Eye, EyeOff } from "lucide-react";
import { dropPassword, useNewPassword } from "@/lib/new-password";
import type { SearchCluster, SearchClusterPatch } from "@/lib/search-api";
import { CopyButton } from "../copy";
import { useCovered } from "../covered";
import { refusal, type Refusal } from "../doing";
import { AddButton, Refused, type useKept } from "../settings";
import { dateAt } from "../trace";
import { useSearch, why } from "./data";

export type Kept = ReturnType<typeof useKept>;
/** Saves a change of the page's branch, with the way back to what it was. */
export function useSave({ save }: Kept) {
  const { cluster: c, change } = useSearch();
  return (patch: SearchClusterPatch, say: string, after?: () => void) => {
    const was = Object.fromEntries(Object.keys(patch).map((k) => [k, c[k as keyof SearchClusterPatch] ?? null])) as SearchClusterPatch;
    const set = async (to: SearchClusterPatch) => {
      await change(c, to);
      after?.();
    };
    return save(() => set(patch), { say, undo: () => set(was) });
  };
}

export const Is = ({ children }: { children: ReactNode }) => <span className="ns-goes">{children}</span>;

export const DAY = 86_400;
export const EXPIRES = [[0, "Works until it's revoked"], [DAY, "For a day"], [30 * DAY, "For 30 days"], [90 * DAY, "For 90 days"], [365 * DAY, "For a year"]] as const;
/** With its year where that isn't this one. */
export const day = (s: number) => {
  const year = new Date(s * 1000).getFullYear();
  return `${dateAt(s)}${year === new Date().getFullYear() ? "" : `, ${year}`}`;
};
/** Names as people type them: "products, logs-*". */
export const namesIn = (text: string) => text.split(/[\s,]+/).filter(Boolean);

/** Something that takes a while and can be refused: the button waits, and why it was refused is said under it. */
export function useWait() {
  const [busy, set] = useState("");
  const [no, say] = useState<Refusal>();
  const run = async (what: string, act: () => Promise<unknown>) => {
    set(what);
    say(undefined);
    try {
      await act();
    } catch (e) {
      say(refusal(e, why(e).replace(/([^.!?])$/, "$1."), () => void run(what, act)));
    }
    set("");
  };
  return { busy, run, no: no && <Refused {...no} /> };
}

type Fields = (name: string) => string;
type FormProps = {
  label: string;
  verb: string;
  busy: string;
  under?: ReactNode;
  children: ReactNode;
  /** Answers with what's wrong with what was typed, or nothing once it's done. */
  send: (said: Fields) => Promise<string | undefined | void> | string | undefined | void;
  /** It was opened, so what it needs can be read. */
  opens?: () => void;
  /** It was opened from elsewhere, and this puts it away. */
  closed?: () => void;
};
/** A few fields where their answer will stand. Escape closes it and nothing under it. */
export function AddForm({ label, verb, busy, under, children, send, opens, closed }: FormProps) {
  const [open, set] = useState<boolean | undefined>(closed && true);
  const show = (to: boolean) => (!to && closed ? closed() : set(to));
  const [wrong, say] = useState("");
  const [now, work] = useState(false);
  if (!open)
    return (
      <AddButton
        autoFocus={open === false}
        onClick={() => {
          opens?.();
          show(true);
        }}
      >
        {label}
      </AddButton>
    );
  return (
    <form
      className="se-form"
      onChange={() => say("")}
      onSubmit={async (e) => {
        e.preventDefault();
        if (now) return;
        const form = new FormData(e.currentTarget);
        work(true);
        try {
          const no = await send((name) => String(form.get(name) ?? "").trim());
          if (no) say(no);
          else show(false);
        } catch (e) {
          say(why(e));
        }
        work(false);
      }}
      onKeyDown={(e) => {
        if (e.key !== "Escape") return;
        e.preventDefault();
        e.stopPropagation();
        show(false);
      }}
    >
      {children}
      {under && <p>{under}</p>}
      {wrong && (
        <p role="alert" data-wrong="">
          {wrong}
        </p>
      )}
      <footer>
        <button type="submit" className="ls-button" disabled={now}>
          {now ? busy : verb}
        </button>
        <button type="button" className="ls-button" data-quiet onClick={() => show(false)}>
          Cancel
        </button>
      </footer>
    </form>
  );
}
/** One of its fields, with what it's for beside it. */
export const Row = ({ name, children }: { name: string; children: ReactNode }) => (
  <div className="se-field">
    <span>{name}</span>
    {children}
  </div>
);
export const Input = ({ label, ...rest }: Omit<ComponentProps<"input">, "className"> & { label: string }) => <input className="ls-text" aria-label={label} autoComplete="off" autoCapitalize="none" spellCheck={false} {...rest} />;

export type Secret = { name: string; value: string; /** Nothing to hide, as a user's name. */ open?: boolean };
/** What was in one answer only. It's forgotten with the page. */
export function ShownOnce({ title, says, all, children, done }: { title: string; says?: ReactNode; all: readonly Secret[]; children?: ReactNode; done: () => void }) {
  const [open, show] = useState(false);
  useCovered(open, () => show(false));
  return (
    <div className="se-once" role="status">
      <header>
        <strong>{title}</strong>
        <p>{says ?? "Copy it now, roll can't show it again."}</p>
      </header>
      {all.map((s) => (
        <div key={s.name}>
          <span>{s.name}</span>
          <code>{open || s.open ? s.value : "••••••••••••••••"}</code>
          <CopyButton what={`Copy: ${s.name}`} secret={async () => s.value} />
        </div>
      ))}
      <footer>
        {children}
        <button type="button" className="ls-button" data-quiet onClick={() => show(!open)}>
          {open ? <EyeOff /> : <Eye />}
          {open ? "Hide" : "Show"}
        </button>
        <button type="button" className="ls-button" onClick={done}>
          I have it
        </button>
      </footer>
    </div>
  );
}
/** The password the cluster was made with, for whoever made it a moment ago. Not once it has another one. */
export function useMadeWith(c: Pick<SearchCluster, "id" | "password_rotated_at">) {
  const made = useNewPassword(c.id);
  return c.password_rotated_at ? undefined : made;
}
export function MadeWith({ of: c }: { of: SearchCluster }) {
  const made = useMadeWith(c);
  return (
    made && (
      <ShownOnce
        title="Its password"
        says="Copy it now. It's gone once this page is loaded again, and roll can't show it after that."
        all={[{ name: "User", value: c.username, open: true }, { name: "Password", value: made }]}
        done={() => dropPassword(c.id)}
      />
    )
  );
}
