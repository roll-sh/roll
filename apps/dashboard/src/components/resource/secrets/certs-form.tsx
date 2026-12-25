import { useState, type ReactNode } from "react";
import { useKnown } from "@/lib/known";
import { noticeFailed, showNotice } from "@/lib/notice";
import { toDo } from "@/lib/reauth";
import { usePageAddress } from "../address";
import { Pick as Choose } from "../settings";
import { Chips, CopyText, Fact } from "../values";
import { daysOf, fills, worksFor } from "./certs";
import { pathOf, read, type Project } from "./data";
import { Title } from "./line";
import { MarkOf } from "./marks";
import { Input } from "./let-in";
import type { Room } from "./several";
import type { Mark } from "./ways";
import { useWho } from "./who";
import { first, many, notAll, when } from "./words";

/** One of them, opened. `again` reads them all once more. */
export type Of<T> = { room: Room; x: T; again: () => Promise<void> };
export const marks = { web: "globe", ca: "shield", ssh: "terminal", key: "key" } as const satisfies Record<string, Mark>;

/** Does one thing the server has to agree to, says so, and reads them again. */
export function useDo(again: () => Promise<void>) {
  const [busy, setBusy] = useState(false);
  /** `say`: "Renew web". */
  const run = async (say: string, act: () => Promise<unknown>, done?: string) => {
    setBusy(true);
    let well = true;
    try {
      await toDo(say, act);
      if (done) showNotice({ text: done });
    } catch (e) {
      well = false;
      noticeFailed(`Couldn't ${say.charAt(0).toLowerCase()}${say.slice(1)}`, e);
    }
    await again();
    setBusy(false);
    return well;
  };
  return { busy, run };
}

export function useFields<K extends string>(start: Record<K, string>) {
  const [v, setV] = useState(start);
  return { v, set: (id: K) => (x: string) => setV((o) => ({ ...o, [id]: x })), setV };
}

/** A whole number typed in a field; nothing typed is right too. */
export const numberWrong = (v: string, min: number, max: number) => (!v.trim() || (/^\d+$/.test(v.trim()) && +v >= min && +v <= max) ? undefined : `A number, ${min} to ${max}`);

type Form = {
  /** A page of its own; without it, it stands in what's opened. */
  head?: { mark: Mark; title: string; does: string };
  back: () => void;
  /** What it does, as a request to sign in again says it: "Add web". */
  say: string;
  word: string;
  doing: string;
  /** What's wrong, for all of it or only under "More". */
  wrong?: unknown;
  rare?: (tried: boolean) => ReactNode;
  rareWrong?: unknown;
  save: () => Promise<unknown>;
  children: (tried: boolean) => ReactNode;
  /** What saving does that isn't seen. */
  note?: ReactNode;
};
/** Escape goes back, and what the server refuses stands under it with everything still typed. */
export function CertForm({ head, back, say, word, doing, wrong, rare, rareWrong, save, children, note }: Form) {
  const [more, setMore] = useState(false);
  const [tried, setTried] = useState(false);
  const [busy, setBusy] = useState(false);
  const [failed, setFailed] = useState("");
  return (
    <form
      className={head ? "sk-letting sk-sending" : "sk-letting sk-plan"}
      onChange={() => failed && setFailed("")}
      onSubmit={async (e) => {
        e.preventDefault();
        setTried(true);
        if (rareWrong) setMore(true);
        if (busy) return;
        if (wrong || rareWrong) {
          // To the first field that isn't right, once it says so.
          const form = e.currentTarget;
          setTimeout(() => form.querySelector<HTMLElement>('[aria-invalid="true"]')?.focus());
          return;
        }
        setBusy(true);
        setFailed("");
        try {
          await toDo(say, save);
        } catch (e) {
          setFailed(`Couldn't ${say.charAt(0).toLowerCase()}${say.slice(1)}: ${e instanceof Error ? e.message : String(e)}`);
        }
        setBusy(false);
      }}
      onKeyDown={(e) => {
        if (e.key !== "Escape") return;
        e.preventDefault();
        e.stopPropagation();
        back();
      }}
    >
      {head && (
        <>
          <Title mark={<MarkOf mark={head.mark} size={20} />} from="New" back={back}>
            {head.title}
          </Title>
          <p className="sk-does">{head.does}</p>
        </>
      )}
      {children(tried)}
      {more && rare?.(tried)}
      <div className="sk-letting-end">
        <button className="ls-button" disabled={busy}>
          {busy ? doing : word}
        </button>
        {!head && (
          <button type="button" className="ls-button" data-quiet onClick={back}>
            Cancel
          </button>
        )}
        {!more && rare && (
          <button type="button" className="ls-button" data-quiet onClick={() => setMore(true)}>
            More
          </button>
        )}
        {note && <p className="sk-note">{note}</p>}
      </div>
      {failed && (
        <p className="sk-bad" role="alert">
          {failed}
        </p>
      )}
    </form>
  );
}
/** A line of a form whose control isn't a field. */
export function Ask({ label, hint, wrong, children }: { label: string; hint?: ReactNode; wrong?: string; children: ReactNode }) {
  return (
    <div className="sk-asks-for">
      <span>{label}</span>
      {children}
      {(wrong || hint) && <small data-bad={wrong ? "" : undefined}>{wrong ?? hint}</small>}
    </div>
  );
}
export const endWrong = (works: string, days: string) => (works === "other" ? (days.trim() ? numberWrong(days, 1, 3650) : "Say how many") : undefined);
/** When a key that gets certificates stops working. */
export function WorksFor({ works, days, set, tried }: { works: string; days: string; set: (id: "works" | "days") => (x: string) => void; tried: boolean }) {
  const wrong = endWrong(works, days);
  const last = wrong ? undefined : daysOf(works, days);
  return (
    <>
      <Ask label="Works for" hint={works === "never" ? "Until somebody revokes it" : last ? `Until ${when(Date.now() + last * 86_400_000)}. Nothing renews with it after that` : undefined}>
        <Choose label="Works for" value={works} options={worksFor} onChange={set("works")} />
      </Ask>
      {works === "other" && <Input field={{ id: "days", label: "Days", placeholder: "180" }} value={days} set={set("days")} auto shown={tried ? wrong : undefined} />}
    </>
  );
}
/** Where it may be used. None picked is everywhere. */
export function OnlyIn({ of, on, set }: { of: Project; on: string[]; set: (v: string[]) => void }) {
  return (
    <Ask label="Only in" hint={on.length ? "Whoever may change these can use it there" : "Everywhere, for whoever may change every environment"}>
      <Chips label="Only in" of={of.envs} on={on} set={set} />
    </Ask>
  );
}

export function Copied({ name, text, label }: { name: string; text: string; label?: string }) {
  return (
    <div className="sk-fact">
      <span>{name}</span>
      <span className="sk-its-id">
        <code title={text}>{text}</code>
        <CopyText text={text} label={label ?? `Copy ${name.charAt(0).toLowerCase()}${name.slice(1)}`} />
      </span>
    </div>
  );
}
/** The secrets that are filled from one, each a link to it. */
export function InSecrets({ of, id }: { of: Project; id: string }) {
  const { go } = usePageAddress();
  const those = fills(of.secrets, id);
  return (
    <Fact name="Secrets">
      <b className="sk-gives">
        {those.map((s) => (
          <button key={s.id} className="sk-link" title={s.path === "/" ? undefined : s.path.slice(1)} onClick={() => go({ place: null, item: s.id, env: s.envs[0] })}>
            <code>{s.key}</code>
          </button>
        ))}
        {!those.length && (of.half ? notAll : "None yet")}
      </b>
    </Fact>
  );
}
export function Made({ x }: { x: { id: string; created_by: string; created_at: number } }) {
  const who = useWho();
  return (
    <>
      <Fact name="Added by">
        <b>
          {first(who(x.created_by))}, {when(x.created_at)}
        </b>
      </Fact>
      <Copied name="Its id" text={x.id} />
    </>
  );
}
/** What one certificate authority says of itself, asked for once it's looked at. */
export const useOf = <T,>(room: Room, path: string) => {
  const at = `${pathOf(room.project.id)}/${path}`;
  return useKnown<T>(at, { every: 30_000, read: () => read(at) });
};
export function saveFile(name: string, text: string) {
  const url = URL.createObjectURL(new Blob([text], { type: "text/csv" }));
  Object.assign(document.createElement("a"), { href: url, download: name }).click();
  URL.revokeObjectURL(url);
}
export const forLong = (min: number) => (min % 10080 === 0 ? many(min / 10080, "week") : min % 1440 === 0 ? many(min / 1440, "day") : min % 60 === 0 ? many(min / 60, "hour") : many(min, "minute"));
