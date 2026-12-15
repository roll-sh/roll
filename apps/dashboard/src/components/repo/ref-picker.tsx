import { useNavigate } from "@tanstack/react-router";
import { Check, ChevronDown, GitBranch, Search, Tag } from "lucide-react";
import { useCallback, useEffect, useMemo, useRef, useState, type KeyboardEvent } from "react";
import { codeApi, type Ref } from "@/lib/code-api";
import { shortId } from "@/lib/code-names";
import { Connecting } from "../loading";
import { useDismiss } from "../menu-keys";
import { Link } from "@/components/link";
import { branchesHref } from "./paths";

type Kind = "branches" | "tags";

const isTag = (name: string) => name.startsWith("refs/tags/");
/** A ref as people say it: `v1.2.0`, not `refs/tags/v1.2.0`. */
const short = (name: string) => name.replace(/^refs\/(tags|heads)\//, "");
const natural = (a: string, b: string) => a.localeCompare(b, "en", { numeric: true });

/**
 * Switch the page to another branch or tag, keeping the section and path. It opens on a field to
 * type in (Enter takes the first match), the branches and the tags a toggle apart (the default
 * branch first, the newest tag first), with the ref being read filled and ticked. The arrows walk the
 * list from the field and back; Escape closes it and gives the button the focus again.
 */
export function RefPicker({
  repo,
  rev,
  kind,
  path = "",
  defaultBranch,
}: {
  repo: string;
  rev: string;
  kind: "tree" | "blob" | "commits";
  path?: string;
  defaultBranch?: string;
}) {
  const navigate = useNavigate();
  const [open, setOpen] = useState(false);
  const [refs, setRefs] = useState<Ref[] | null>(null);
  // A read that failed is said with a Retry, never "No branches yet".
  const [refsError, setRefsError] = useState<string | null>(null);
  const [q, setQ] = useState("");
  const [tab, setTab] = useState<Kind>("branches");
  const box = useRef<HTMLDivElement>(null);
  const trigger = useRef<HTMLButtonElement>(null);
  const field = useRef<HTMLInputElement>(null);
  const list = useRef<HTMLUListElement>(null);

  useEffect(() => {
    if (!open || refs || refsError) return;
    codeApi.refs(repo).then(setRefs, (e: unknown) => setRefsError(e instanceof Error ? e.message : String(e)));
  }, [open, refs, refsError, repo]);
  useDismiss(open, useCallback(() => setOpen(false), []), box, trigger);

  const toggle = () => {
    if (!open) {
      setQ("");
      setTab(isTag(rev) ? "tags" : "branches");
    }
    setOpen(!open);
  };

  const sorted = useMemo(() => {
    const all = refs ?? [];
    return {
      branches: all.filter((r) => !isTag(r.name)).sort((a, b) => Number(b.name === defaultBranch) - Number(a.name === defaultBranch) || natural(short(a.name), short(b.name))),
      tags: all.filter((r) => isTag(r.name)).sort((a, b) => natural(short(b.name), short(a.name))),
    };
  }, [refs, defaultBranch]);
  const word = q.trim().toLowerCase();
  const match = (r: Ref) => !word || short(r.name).toLowerCase().includes(word);
  const shown = sorted[tab].filter(match);
  const other: Kind = tab === "tags" ? "branches" : "tags";
  const elsewhere = word ? sorted[other].filter(match).length : 0;

  const to = (r: string) => {
    const p = path.split("/").filter(Boolean).map(encodeURIComponent).join("/");
    const base = `/${repo}/${kind}/${encodeURIComponent(r)}`;
    return kind === "commits" ? `${base}${path ? `?path=${encodeURIComponent(path)}` : ""}` : `${base}${p ? `/${p}` : ""}`;
  };
  const go = (name: string) => {
    setOpen(false);
    navigate({ href: to(name) });
  };

  const keys = (e: KeyboardEvent<HTMLDivElement>) => {
    const arrow = e.key === "ArrowDown" || e.key === "ArrowUp";
    // Up or Down on the closed picker's button opens it.
    if (!open) {
      if (arrow && e.target === trigger.current) {
        e.preventDefault();
        toggle();
      }
      return;
    }
    if (arrow) {
      const options = [...(list.current?.querySelectorAll<HTMLElement>('[role="option"]') ?? [])];
      const at = options.indexOf(document.activeElement as HTMLElement);
      e.preventDefault();
      if (e.key === "ArrowDown") (options[at + 1] ?? options[at])?.focus();
      else if (at <= 0) field.current?.focus();
      else options[at - 1].focus();
    } else if (e.key === "Enter" && e.target === field.current && shown[0]) {
      e.preventDefault();
      go(shown[0].name);
    }
  };

  const hash = rev.startsWith("cs_") || /^[0-9a-f]{40,64}$/.test(rev);
  const label = hash ? shortId(rev) : short(rev);
  const Mark = isTag(rev) ? Tag : GitBranch;

  return (
    <div ref={box} className="relative" onKeyDown={keys}>
      <button
        ref={trigger}
        type="button"
        onClick={toggle}
        className={`flex h-8 max-w-56 items-center gap-1.5 rounded-lg border bg-panel px-2.5 font-mono text-[12px] outline-none transition-colors duration-150 hover:border-line-2 focus-visible:ring-2 focus-visible:ring-accent/70 ${
          open ? "border-line-2" : "border-line"
        }`}
        aria-haspopup="listbox"
        aria-expanded={open}
      >
        <Mark className="size-3.5 shrink-0 text-subtle" strokeWidth={1.5} />
        <span title={label} className="truncate">
          {label}
        </span>
        <ChevronDown className={`size-3.5 shrink-0 text-subtle transition-transform duration-150 motion-reduce:transition-none ${open ? "rotate-180" : ""}`} strokeWidth={1.5} />
      </button>
      {open && (
        <div className="pop pop-in absolute top-[calc(100%+6px)] left-0 z-30 w-[22rem] max-w-[calc(100vw-2rem)] origin-top-left overflow-hidden rounded-xl">
          <label className="flex h-10 items-center gap-2.5 border-b border-line px-3.5">
            <Search className="size-4 shrink-0 text-subtle" strokeWidth={1.5} />
            <input
              ref={field}
              autoFocus
              value={q}
              onChange={(e) => setQ(e.target.value)}
              placeholder="Find a branch or tag"
              aria-label="Find a branch or tag"
              className="h-full min-w-0 flex-1 bg-transparent text-[13px] outline-none placeholder:text-subtle"
            />
          </label>
          <div role="group" aria-label="Kind of ref" className="flex gap-1 px-1.5 pt-1.5 text-[12px]">
            {(["branches", "tags"] as const).map((k) => (
              <button
                key={k}
                type="button"
                aria-pressed={tab === k}
                onClick={() => setTab(k)}
                className={`flex h-7 items-center gap-1.5 rounded-md px-2.5 outline-none transition-colors duration-150 focus-visible:bg-fg/[0.06] focus-visible:text-fg ${
                  tab === k ? "bg-fg/[0.08] font-medium text-fg" : "text-muted hover:bg-fg/[0.06] hover:text-fg"
                }`}
              >
                {k === "branches" ? "Branches" : "Tags"}
                {refs && <span className="font-mono text-[11px] font-normal text-subtle tabular-nums">{sorted[k].length}</span>}
              </button>
            ))}
          </div>
          {!refs ? (
            <div className="px-4 py-3">
              <Connecting shape="lines" rows={3} label="Loading branches and tags…" />
            </div>
          ) : (
            <>
              <ul ref={list} role="listbox" aria-label={tab === "tags" ? "Tags" : "Branches"} className="max-h-72 space-y-px overflow-y-auto overscroll-contain p-1.5 [scrollbar-width:thin]">
                {shown.map((r) => {
                  const on = r.name === rev;
                  const Row = isTag(r.name) ? Tag : GitBranch;
                  return (
                    <li key={r.name}>
                      <button
                        type="button"
                        role="option"
                        aria-selected={on}
                        onClick={() => go(r.name)}
                        className={`group flex h-8 w-full items-center gap-2.5 rounded-md px-2.5 text-left outline-none transition-colors duration-100 hover:bg-fg/[0.06] focus-visible:bg-fg/[0.06] ${on ? "bg-fg/[0.06]" : ""}`}
                      >
                        <Row className={`size-3.5 shrink-0 ${on ? "text-fg" : "text-subtle"}`} strokeWidth={1.5} />
                        <span title={short(r.name)} className={`min-w-0 truncate font-mono text-[12.5px] ${on ? "text-fg" : "text-fg/80 group-hover:text-fg group-focus-visible:text-fg"}`}>
                          {short(r.name)}
                        </span>
                        {r.name === defaultBranch && <span className="shrink-0 rounded bg-fg/[0.08] px-1.5 py-px text-[10.5px] text-muted">default</span>}
                        {on ? (
                          <Check className="ml-auto size-3.5 shrink-0 text-fg" strokeWidth={2} />
                        ) : (
                          <span className="ml-auto hidden shrink-0 pl-2 font-mono text-[10.5px] text-subtle group-hover:inline group-focus-visible:inline">{shortId(r.changeset)}</span>
                        )}
                      </button>
                    </li>
                  );
                })}
                {refsError ? (
                  <li role="alert" className="px-2 py-4 text-center text-[12.5px] text-danger">
                    Couldn&apos;t read its {tab}: {refsError}{" "}
                    <button type="button" onClick={() => setRefsError(null)} className="text-accent hover:underline">
                      Retry
                    </button>
                  </li>
                ) : !refs ? (
                  <li className="px-2 py-3">
                    <Connecting shape="lines" rows={2} label={`Reading its ${tab}…`} />
                  </li>
                ) : (
                  shown.length === 0 && <li className="px-2 py-5 text-center text-[12.5px] text-subtle">{word ? `No ${tab === "tags" ? "tag" : "branch"} matches “${q.trim()}”.` : tab === "tags" ? "No tags yet." : "No branches yet."}</li>
                )}
              </ul>
              {elsewhere > 0 && (
                <button
                  type="button"
                  onClick={() => setTab(other)}
                  className="flex w-full items-center justify-center border-t border-line py-2 text-[12px] text-muted outline-none transition-colors duration-150 hover:text-fg focus-visible:text-fg"
                >
                  {elsewhere} {other === "tags" ? (elsewhere === 1 ? "tag matches" : "tags match") : elsewhere === 1 ? "branch matches" : "branches match"}
                </button>
              )}
              {refs && (
                <Link href={branchesHref(repo, tab === "tags" ? "tags" : undefined)} onClick={() => setOpen(false)} className="flex w-full items-center justify-center border-t border-line py-2 text-[12px] text-muted outline-none transition-colors duration-150 hover:text-fg focus-visible:text-fg">
                  View all {tab}
                </Link>
              )}
            </>
          )}
        </div>
      )}
    </div>
  );
}
