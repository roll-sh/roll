import { useMemo, useRef, useState, type KeyboardEvent, type ReactNode } from "react";
import { Braces } from "lucide-react";
import { Popover, PopoverPopup, PopoverTrigger } from "@/components/agents/ui/popover";
import { BUILTINS, complete, completions, openRef } from "@/lib/var-refs";
import { Typed } from "../values";
import type { Desk } from "./desk";
import { plain, useNeighbours } from "./vars";

/**
 * A variable's value being typed. It can point at another one, `${{ api.URL }}`: picked from a list, or
 * typed with what fits offered under it.
 */
export function ValueField({ desk, own, value, set, label, placeholder, paste, auto, enter, bare }: { desk: Desk; /** This service's own names. */ own: readonly string[]; value: string; set: (v: string) => void; label: string; placeholder?: string; paste?: (text: string) => boolean; auto?: boolean; /** One of several: only what's typed can point at another one. */ bare?: boolean; enter: () => void }) {
  const [wanted, want] = useState(false);
  const field = useRef<HTMLDivElement>(null);
  const typing = openRef(value);
  const near = useNeighbours(desk, wanted || !!typing).value;
  const offered = typing && near ? completions(typing.partial, { own: [...own], services: near }, 5) : [];
  const take = (choice: string) => {
    set(complete(value, choice));
    field.current?.querySelector("textarea")?.focus({ preventScroll: true });
  };
  const keys = (e: KeyboardEvent) => {
    if (e.key !== "Tab" || e.shiftKey || !offered.length) return;
    e.preventDefault();
    take(offered[0]);
  };
  /** Where the caret was, which the field still knows after losing the focus. */
  const insert = (name: string) => {
    const text = field.current?.querySelector("textarea");
    const [from, to] = value && text ? [text.selectionStart, text.selectionEnd] : [0, 0];
    set(value.slice(0, from) + `\${{ ${name} }}` + value.slice(to));
    requestAnimationFrame(() => text?.focus({ preventScroll: true }));
  };
  return (
    <div className="ap-value" ref={field} onKeyDownCapture={keys}>
      <Typed auto={auto} value={value} set={set} label={label} placeholder={placeholder} paste={paste} enter={enter} plain={plain(value) || (!!typing && !value.slice(0, typing.start).trim())} />
      {offered.length > 0 && (
        <div className="ap-offered" role="group" aria-label="What it could point at">
          {offered.map((o, i) => (
            <button key={o} type="button" onClick={() => take(o)}>
              {o}
              {i === 0 && <kbd>Tab</kbd>}
            </button>
          ))}
        </div>
      )}
      {!bare && <PointAt own={own} near={near} want={() => want(true)} take={insert} />}
    </div>
  );
}

/** Can't be undone, so it says what it means before it's saved. One click takes the tick off. */
export function SealIt({ on, set, service, many, children }: { on: boolean; set: (on: boolean) => void; service: string; many?: boolean; /** What's sealed. */ children: ReactNode }) {
  return (
    <label className="sk-check">
      <input type="checkbox" checked={on} onChange={(e) => set(e.target.checked)} />
      <span>
        Seal {children}: {service} runs with {many ? "them" : "it"}, and nobody can read {many ? "them" : "it"} again.
      </span>
    </label>
  );
}

function PointAt({ own, near, want, take }: { own: readonly string[]; near: ReturnType<typeof useNeighbours>["value"]; want: () => void; take: (name: string) => void }) {
  const [open, setOpen] = useState(false);
  const [find, setFind] = useState("");
  const all = useMemo(() => [...own.map((n) => ["", n] as const), ...(near ?? []).flatMap((s) => [...new Set([...s.vars, ...BUILTINS])].map((n) => [s.name, n] as const))], [own, near]);
  const text = find.trim().toLowerCase();
  const found = all.filter(([s, n]) => text.split(/[\s.]+/).every((w) => `${s} ${n}`.toLowerCase().includes(w))).slice(0, 60);
  const pick = ([s, n]: readonly [string, string]) => {
    setOpen(false);
    take(s ? `${s}.${n}` : n);
  };
  return (
    <Popover
      open={open}
      onOpenChange={(o) => {
        setOpen(o);
        setFind("");
        if (o) want();
      }}
    >
      <PopoverTrigger className="sk-button ap-point" title="Points at another variable, so there's only one to change">
        <Braces />
        Use another one's
      </PopoverTrigger>
      <PopoverPopup align="end" sideOffset={6} className="ap-points">
        <input autoFocus value={find} aria-label="Find a variable" placeholder="Find a variable" spellCheck={false} autoComplete="off" autoCapitalize="off" onChange={(e) => setFind(e.target.value)} onKeyDown={(e) => {
          if (e.key !== "Enter") return;
          e.preventDefault();
          if (found[0]) pick(found[0]);
        }} />
        <ul>
          {found.map((f, i) => (
            <li key={f.join(".")}>
              {(!i || found[i - 1][0] !== f[0]) && <h4>{f[0] || "This service"}</h4>}
              <button type="button" onClick={() => pick(f)}>
                {f[1]}
              </button>
            </li>
          ))}
          {!found.length && <li className="ap-none">{near ? "Nothing matches" : "One moment…"}</li>}
        </ul>
      </PopoverPopup>
    </Popover>
  );
}
