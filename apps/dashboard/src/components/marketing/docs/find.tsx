import { useNavigate } from "@tanstack/react-router";
import { CornerDownLeft, Search } from "lucide-react";
import { useCallback, useEffect, useId, useRef, useState, type KeyboardEvent, type ReactNode } from "react";
import { DOCS } from "@/lib/docs";
import { around, findDocs, type Findable } from "@/lib/docs-search";
import { FOCUS } from "../nav-panels";
import "./docs.css";

/** Shown before anything is typed: where most people begin. */
const FIRST = ["/docs/start/by-hand", "/docs/apps/deploy", "/docs/sandboxes/one-command", "/docs/redis/create", "/docs/access/connect", "/docs/reference/problems"];

/** The docs' search and its key, ⌘K or Ctrl K, which only the docs' pages have. */
export function useFind(): { open: () => void; dialog: ReactNode } {
  const [on, setOn] = useState(false);
  const open = useCallback(() => setOn(true), []);
  const close = useCallback(() => setOn(false), []);
  useEffect(() => {
    const key = (e: globalThis.KeyboardEvent) => {
      if (e.key.toLowerCase() !== "k" || !(e.metaKey || e.ctrlKey) || e.shiftKey || e.altKey) return;
      e.preventDefault();
      setOn((was) => !was);
    };
    window.addEventListener("keydown", key);
    return () => window.removeEventListener("keydown", key);
  }, []);
  return { open, dialog: on ? <Find onClose={close} /> : null };
}

/** What opens it: the look of a field, with its key at the end. */
export function FindButton({ onClick, className = "" }: { onClick: () => void; className?: string }) {
  const [mac, setMac] = useState(true);
  useEffect(() => setMac(/mac|iphone|ipad/i.test(navigator.userAgent)), []);
  return (
    <button
      type="button"
      onClick={onClick}
      aria-keyshortcuts="Meta+K Control+K"
      className={`flex w-full items-center gap-2.5 rounded-lg border border-line bg-panel px-3 text-left text-subtle transition-colors duration-150 hover:border-line-2 hover:text-muted ${FOCUS} ${className}`}
    >
      <Search className="size-4 shrink-0" strokeWidth={1.5} />
      Search the docs
      <kbd className="ml-auto font-sans text-[11.5px] tracking-wide text-subtle max-sm:hidden">{mac ? "⌘K" : "Ctrl K"}</kbd>
    </button>
  );
}

const START: Findable[] = FIRST.flatMap((path) => DOCS.flatMap((s) => s.pages).filter((p) => p.path === path).map((p) => ({ path, page: p.title, section: p.section, text: p.description })));

function Find({ onClose }: { onClose: () => void }) {
  const box = useRef<HTMLDialogElement>(null);
  const list = useRef<HTMLUListElement>(null);
  const id = useId();
  const navigate = useNavigate();
  const [query, setQuery] = useState("");
  const [at, setAt] = useState(0);
  const [all, setAll] = useState<Findable[] | "failed">();
  useEffect(() => {
    box.current?.showModal();
    let gone = false;
    import("@/lib/docs-server")
      .then(({ loadFindable }) => loadFindable())
      .then((found) => !gone && setAll(found), () => !gone && setAll("failed"));
    return () => {
      gone = true;
    };
  }, []);
  const asked = query.trim();
  const found = !asked ? START : Array.isArray(all) ? findDocs(all, asked) : [];
  const href = (f: Findable) => f.path + (f.id ? `#${f.id}` : "");
  const go = (f: Findable) => {
    onClose();
    void navigate({ href: href(f) });
  };
  const move = (to: number) => {
    setAt(to);
    list.current?.children[to]?.scrollIntoView({ block: "nearest" });
  };
  const key = (e: KeyboardEvent) => {
    if (e.key === "ArrowDown" || e.key === "ArrowUp") {
      e.preventDefault();
      if (found.length) move((at + (e.key === "ArrowDown" ? 1 : -1) + found.length) % found.length);
    } else if (e.key === "Enter" && found[at] && !e.nativeEvent.isComposing) {
      e.preventDefault();
      go(found[at]);
    }
  };
  return (
    <dialog ref={box} aria-label="Search the docs" onClose={onClose} onClick={(e) => e.target === e.currentTarget && onClose()} className="docs-find pop">
      <div className="flex items-center gap-3 px-4">
        <Search className="size-4 shrink-0 text-subtle" strokeWidth={1.5} />
        <input
          autoFocus
          value={query}
          onChange={(e) => {
            setQuery(e.target.value);
            setAt(0);
          }}
          onKeyDown={key}
          placeholder="Search the docs"
          aria-label="Search the docs"
          role="combobox"
          aria-expanded={found.length > 0}
          aria-controls={`${id}-list`}
          aria-activedescendant={found[at] ? `${id}-${at}` : undefined}
          autoComplete="off"
          spellCheck={false}
          className="h-13 min-w-0 flex-1 bg-transparent text-[16px] text-fg outline-none placeholder:text-subtle sm:text-[15px]"
        />
        <button type="button" onClick={onClose} className={`rounded-md px-2 py-1 text-[12px] text-subtle transition-colors duration-150 hover:text-fg ${FOCUS}`}>
          Close
        </button>
      </div>
      <ul ref={list} id={`${id}-list`} role="listbox" aria-label="Results" className="max-h-[min(26rem,60dvh)] overflow-y-auto overscroll-contain border-t border-line p-2 empty:hidden">
        {found.map((f, i) => (
          <li
            key={href(f)}
            id={`${id}-${i}`}
            role="option"
            aria-selected={i === at}
            onPointerMove={() => i !== at && setAt(i)}
            onClick={() => go(f)}
            className={`group flex cursor-pointer items-center gap-3 rounded-lg px-3 py-2.5 ${i === at ? "bg-fg/[0.06]" : ""}`}
          >
            <span className="min-w-0 flex-1">
              <span className="flex min-w-0 items-baseline gap-2">
                <span className={`truncate text-[14px] text-fg ${f.heading?.startsWith("roll ") ? "font-mono text-[12.5px]" : ""}`}>{f.heading ?? f.page}</span>
                <span className="shrink-0 text-[12px] text-subtle max-sm:hidden">{f.heading ? f.page : f.section}</span>
              </span>
              <span className="mt-0.5 block truncate text-[12.5px] text-muted">{around(f.text, asked)}</span>
            </span>
            <CornerDownLeft className={`size-3.5 shrink-0 text-subtle ${i === at ? "" : "invisible"}`} strokeWidth={1.5} />
          </li>
        ))}
      </ul>
      {asked && !found.length && (
        <p role="status" className="border-t border-line px-4 py-6 text-[13.5px] text-muted">
          {!all ? "Looking…" : all === "failed" ? "The search didn't load. Close it and open it again." : `Nothing in the docs has “${asked}”. Try fewer words.`}
        </p>
      )}
    </dialog>
  );
}
