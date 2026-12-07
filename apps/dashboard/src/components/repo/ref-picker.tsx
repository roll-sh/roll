import { useNavigate } from "@tanstack/react-router";
import { ChevronDown, GitBranch } from "lucide-react";
import { useCallback, useEffect, useRef, useState, type KeyboardEvent } from "react";
import { codeApi, type Ref } from "@/lib/code-api";
import { shortId } from "@/lib/code-names";
import { Connecting } from "../ui";
import { useDismiss, walkArrows } from "../menu-keys";

/** Switch the page to another ref, keeping the section and path. `to` builds the URL for a rev. */
export function RefPicker({ repo, rev, kind, path = "" }: { repo: string; rev: string; kind: "tree" | "blob" | "commits"; path?: string }) {
  const navigate = useNavigate();
  const [open, setOpen] = useState(false);
  const [refs, setRefs] = useState<Ref[] | null>(null);
  const box = useRef<HTMLDivElement>(null);

  useEffect(() => {
    if (!open || refs) return;
    codeApi.refs(repo).then(setRefs, () => setRefs([]));
  }, [open, refs, repo]);

  const trigger = useRef<HTMLButtonElement>(null);
  useDismiss(open, useCallback(() => setOpen(false), []), box, trigger);
  // Up or Down on the closed picker's button opens it; then the arrows walk the refs.
  const keys = (e: KeyboardEvent<HTMLDivElement>) => {
    if (!open && e.target === trigger.current && (e.key === "ArrowDown" || e.key === "ArrowUp")) {
      e.preventDefault();
      setOpen(true);
      return;
    }
    walkArrows(e);
  };

  const to = (r: string) => {
    const p = path.split("/").filter(Boolean).map(encodeURIComponent).join("/");
    const base = `/${repo}/${kind}/${encodeURIComponent(r)}`;
    return kind === "commits" ? `${base}${path ? `?path=${encodeURIComponent(path)}` : ""}` : `${base}${p ? `/${p}` : ""}`;
  };
  const label = rev.startsWith("cs_") || /^[0-9a-f]{40,64}$/.test(rev) ? shortId(rev) : rev;

  return (
    <div ref={box} className="relative" onKeyDown={keys}>
      <button
        ref={trigger}
        type="button"
        onClick={() => setOpen((o) => !o)}
        className="flex max-w-56 items-center gap-1.5 rounded-lg border border-line bg-panel px-2.5 py-1.5 font-mono text-[12px] transition hover:border-line-2"
        aria-haspopup="listbox"
        aria-expanded={open}
      >
        <GitBranch className="size-3.5 shrink-0 text-subtle" />
        <span title={label} className="truncate">{label}</span>
        <ChevronDown className="size-3.5 shrink-0 text-subtle" />
      </button>
      {open && (
        <div className="rise absolute top-full left-0 z-20 mt-1 w-64 overflow-hidden rounded-lg border border-line bg-panel">
          <p className="border-b border-line px-3 py-2 text-[11px] text-subtle">Switch ref</p>
          {!refs ? (
            <div className="px-3 py-2 text-[12px] text-subtle"><Connecting shape="lines" rows={2} label="Loading…" /></div>
          ) : (
            <ul className="max-h-72 overflow-y-auto py-1" role="listbox">
              {refs.map((r) => (
                <li key={r.name}>
                  <button
                    type="button"
                    role="option"
                    aria-selected={r.name === rev}
                    onClick={() => {
                      setOpen(false);
                      navigate({ href: to(r.name) });
                    }}
                    className={`flex w-full items-center justify-between gap-2 px-3 py-1.5 text-left font-mono text-[12px] hover:bg-panel-2 focus-visible:bg-panel-2 ${
                      r.name === rev ? "text-fg" : "text-muted"
                    }`}
                  >
                    <span title={r.name} className="truncate">{r.name}</span>
                    <span className="text-[10px] text-subtle">{shortId(r.changeset)}</span>
                  </button>
                </li>
              ))}
            </ul>
          )}
        </div>
      )}
    </div>
  );
}
