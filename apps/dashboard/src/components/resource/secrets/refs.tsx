import { useId, useLayoutEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { accept, parse, suggest, typing, type Listing, type Suggestion } from "@/lib/secrets-refs";
import { useFolders, type Project } from "./data";
import { listed } from "./words";

/** As many as are offered. The rest are found by typing. */
const MOST = 50;
type From = { of: Project; /** Where the value is going to be. */ path: string; into: readonly string[] };

/** A preview has what it reads too, without a value of its own there. */
const has = (of: Project, path: string, key: string, env: string) => {
  const s = of.secrets.find((s) => s.path === path && s.key === key);
  return !!s && (!!of.reads || s.cells[env] !== null);
};
/**
 * What a value takes in from others that isn't there. Nothing is said of what isn't known: a folder that wasn't
 * read, or one they may not look in, in that environment. The field is covered, so only what a name can be is
 * repeated: anything else between the braces may be a piece of a password, or of a file that was pasted.
 */
export function wrongRefs(value: string, self: string, { of, path, into }: From): string[] {
  const known = (folder: string, env: string) => of.look(folder) === "open" && (!!of.reads || !!of.grids.value?.some((g) => g.path === folder && g.environments.includes(env)));
  const nameOf = (slug: string) => of.envs.find((e) => e.slug === slug)?.name ?? slug;
  const at = (envs: readonly string[], folder: string) => `${folder === "/" ? "" : `${folder.slice(1)} in `}${listed(envs.map(nameOf))}`;
  const out = parse(value).flatMap((p) => {
    if (p.kind === "text") return p.brace ? [NO_NAME] : [];
    if (p.kind !== "ref") return [];
    const { env, path: folder, key } = p.ref;
    if (key === self && (env === null || (folder === path && into.includes(env)))) return [`${self} can't take in itself`];
    if (env === null) {
      const lacks = into.filter((e) => known(path, e) && !has(of, path, key, e));
      return lacks.length ? [`There's no ${key} in ${at(lacks, path)}`] : [];
    }
    if (!of.envs.some((e) => e.slug === env)) return of.overview.value?.environments.every((e) => e.slug !== env) ? [`There's no environment ${env} here`] : [];
    // From its own folder it takes nothing that whoever reads it there can't read already. Before it's said where it goes, that's only so where it can go.
    if (!of.opens(env) && !(folder === path && (into.length ? into.every((e) => e === env) : of.may(env)))) return [`You can't see values in ${nameOf(env)}, so none can come from there`];
    return known(folder, env) && !has(of, folder, key, env) ? [`There's no ${key} in ${at([env], folder)}`] : [];
  });
  return [...new Set(out)];
}
const NO_NAME = "What's between ${ and } isn't a name, so it stays as it is";
/** The folders a value takes from. */
const foldersIn = (value: string) => parse(value).flatMap((p) => (p.kind === "ref" && p.ref.env ? [p.ref.path] : []));

/**
 * Around the field a value is typed in (`<Typed>`): after `${` it offers the names that can stand there, and says
 * under it which one isn't there. The field is covered, so names are all that's on screen.
 */
export function TakesIn({ of, path, into, self, value, set, children }: From & { self: string; value: string; set: (v: string) => void; children: ReactNode }) {
  const box = useRef<HTMLDivElement>(null);
  const id = useId();
  const list = useRef<HTMLDivElement>(null);
  const caret = useRef<number>(undefined);
  const [at, move] = useState<number>();
  const [cursor, step] = useState(0);
  const typed = at === undefined ? null : typing(value, at);
  const known = (folder: string) => folder === "/" || of.folders.includes(folder);
  const query = typed?.query;
  const found = useMemo((): ReturnType<typeof suggest> => {
    if (query === undefined) return { items: [] };
    // Before it's said where the value goes, every name in its folder can stand there.
    const here = of.secrets.filter((s) => s.path === path && s.key !== self && (of.reads || !into.length || into.some((e) => s.cells[e]))).map((s) => s.key);
    const envs = of.reads ? [] : of.envs.filter((e) => of.opens(e.slug) && !(into.length === 1 && into[0] === e.slug)).map((e) => e.slug);
    const listing = (env: string, folder: string): Listing | undefined => {
      if (known(folder) && of.look(folder) === undefined) return undefined;
      const under = folder === "/" ? "/" : folder + "/";
      return {
        keys: of.secrets.filter((s) => s.path === folder && s.cells[env]).map((s) => s.key),
        folders: [...new Set(of.folders.filter((f) => f.startsWith(under) && of.look(f) !== "closed").map((f) => f.slice(under.length).split("/")[0]))],
      };
    };
    return suggest(query, here, envs, listing);
  }, [query, of, path, self, into.join()]); // eslint-disable-line react-hooks/exhaustive-deps
  // A folder that wasn't read yet is, once somebody names it.
  useFolders(of, [...foldersIn(value).filter(known), ...(found.need ? [found.need.path] : [])]);
  const items: readonly Suggestion[] = found.items.slice(0, MOST);
  const open = items.length > 0;
  const on = Math.min(cursor, items.length - 1);
  useLayoutEffect(() => {
    list.current?.children[on]?.scrollIntoView?.({ block: "nearest" });
  }, [on]);
  useLayoutEffect(() => {
    if (caret.current !== undefined) box.current?.querySelector("textarea")?.setSelectionRange(caret.current, caret.current);
    caret.current = undefined;
  }, [value]);
  // The field keeps the focus, so it's what says which name is on.
  useLayoutEffect(() => {
    const says = { "aria-autocomplete": "list", "aria-controls": open && id, "aria-activedescendant": open && `${id}-${on}` };
    for (const [k, v] of Object.entries(says)) {
      if (v) box.current?.querySelector("textarea")?.setAttribute(k, v);
      else box.current?.querySelector("textarea")?.removeAttribute(k);
    }
  });
  const go = (to: number | undefined) => {
    move(to);
    step(0);
  };
  const pick = (s: Suggestion) => {
    const next = accept(value, at!, s);
    caret.current = next.caret;
    set(next.value);
    go(next.caret);
  };
  // What's still being typed isn't wrong yet.
  const wrong = open ? [] : wrongRefs(value, self, { of, path, into });
  return (
    <div
      ref={box}
      className="sk-refs"
      onSelect={(e) => e.target instanceof HTMLTextAreaElement && e.target.selectionStart !== at && go(e.target.selectionStart)}
      onChange={(e) => e.target instanceof HTMLTextAreaElement && go(e.target.selectionStart)}
      onBlur={() => go(undefined)}
      onKeyDownCapture={(e) => {
        if (!open || e.nativeEvent.isComposing || e.metaKey || e.ctrlKey || e.shiftKey || !(e.target instanceof HTMLTextAreaElement)) return;
        const by = { ArrowDown: 1, ArrowUp: -1 }[e.key];
        if (by) step((on + by + items.length) % items.length);
        else if (e.key === "Enter" || e.key === "Tab") pick(items[on]);
        else if (e.key === "Escape") go(undefined);
        else return;
        // These are the list's now: in the form Enter saves, and Escape closes it.
        e.preventDefault();
        e.stopPropagation();
      }}
    >
      {children}
      {open && (
        <div ref={list} id={id} className="pop pop-in" role="listbox" aria-label="Names it can take in">
          {items.map((s, i) => (
            // The field keeps the focus, so nothing here takes it.
            <div key={s.kind + s.insert} id={`${id}-${i}`} role="option" aria-selected={i === on} onPointerMove={() => i !== on && step(i)} onPointerDown={(e) => e.preventDefault()} onClick={() => pick(s)}>
              <code title={s.label}>{s.label.replace(/\.$/, "")}</code>
              {s.kind !== "key" && <small>{s.kind === "env" ? "Environment" : "Folder"}</small>}
            </div>
          ))}
        </div>
      )}
      {wrong.length > 0 && (
        <p className="sk-note" role="status">
          {wrong.map((w) => (
            <span key={w}>{w}</span>
          ))}
        </p>
      )}
    </div>
  );
}
