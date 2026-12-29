import { cardHref } from "@/components/resource/address";
import { useNavigate, useLocation } from "@tanstack/react-router";
import { X } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { agentsSurface } from "@/lib/agents-surface";
import { deskKey } from "@/lib/desk-keys";
import { stepDesk } from "@/lib/desk-switch";
import { useOffered, useOpened } from "@/lib/opened";
import { openDesksOverview } from "./desks/overview-open";
import { ShellDialogSheet as DialogSheet } from "./lazy-dialogs";

/**
 * Keys between pages (Linear's "G then H"): `G` and then a letter goes somewhere, `?` lists them.
 * Never while typing in a field, never over the agents (they have their own keys), and the letter
 * after `G` never reaches the page too (a change's `A` approves, secrets' `H` opens its history):
 * it's caught before the page's own handlers.
 */
const PLACES: { key: string; label: string; href: (project: string | null) => string | null }[] = [
  { key: "h", label: "Home", href: () => "/dashboard" },
  { key: "c", label: "Repositories", href: () => "/dashboard/code" },
  { key: "n", label: "Inbox", href: () => "/dashboard/inbox" },
  { key: "a", label: "Connections", href: () => "/dashboard/access" },
  { key: "p", label: "The project's canvas", href: (p) => p && `/dashboard/projects/${p}` },
  { key: "s", label: "The project's secrets", href: (p) => p && cardHref(p, "secrets") },
  { key: "v", label: "Previews", href: (p) => (p ? `/dashboard/projects/${p}/previews` : "/dashboard/previews") },
  { key: "l", label: "The project's logs", href: (p) => p && `/dashboard/projects/${p}/logs` },
  { key: "m", label: "The project's metrics", href: (p) => p && `/dashboard/projects/${p}/metrics` },
];

/** How long after `G` the letter counts. */
const WINDOW_MS = 1200;

const typing = (t: EventTarget | null) =>
  t instanceof HTMLElement && (t.isContentEditable || /^(INPUT|TEXTAREA|SELECT)$/.test(t.tagName) || !!t.closest("[contenteditable=''],[contenteditable='true'],.xterm"));

/** The project the page belongs to, if any (`/dashboard/projects/<id>/…`). */
const projectOf = (path: string) => /^\/dashboard\/projects\/([^/]+)/.exec(path)?.[1] ?? null;

export function GoKeys() {
  const navigate = useNavigate();
  const pathname = useLocation({ select: (l) => l.pathname });
  const [help, setHelp] = useState(false);
  const armed = useRef(0);
  const project = projectOf(pathname);
  const page = useOpened();
  const offered = useOffered();

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.defaultPrevented || e.metaKey || e.ctrlKey || e.altKey || e.repeat) return;
      if (typing(e.target) || agentsSurface.get().open) return;
      const key = e.key.toLowerCase();
      if (armed.current && Date.now() - armed.current < WINDOW_MS) {
        armed.current = 0;
        if (key === "d") {
          e.preventDefault();
          e.stopImmediatePropagation();
          return openDesksOverview();
        }
        const place = PLACES.find((p) => p.key === key);
        const href = place?.href(project);
        if (!href) return;
        e.preventDefault();
        e.stopImmediatePropagation();
        void navigate({ href });
        return;
      }
      if (key === "g" && !e.shiftKey) {
        armed.current = Date.now();
        return;
      }
      // The agents' canvas has its own [ and ], between its views: this has returned by then.
      if ((e.key === "[" || e.key === "]") && !e.shiftKey) {
        e.preventDefault();
        stepDesk(e.key === "]" ? 1 : -1);
        return;
      }
      if (e.key === "?") {
        e.preventDefault();
        setHelp((h) => !h);
      } else if (e.key === "Escape") setHelp(false);
    };
    // Capture: the letter after `G` is handled before any page's own keys see it.
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  }, [navigate, project]);

  return (
    <DialogSheet open={help} onClose={() => setHelp(false)} label="Keyboard shortcuts" className="w-full max-w-sm rounded-xl border border-line-2 bg-sheet p-4 shadow-sheet inset-shadow-highlight">
      <div className="flex items-center justify-between">
        <h2 className="text-[13px] font-semibold tracking-[-0.02em]">Keyboard shortcuts</h2>
        <button type="button" onClick={() => setHelp(false)} aria-label="Close" className="grid size-6 place-items-center rounded-md text-muted hover:bg-fg/[0.06] hover:text-fg">
          <X className="size-3.5" />
        </button>
      </div>
      <ul className="mt-3 space-y-1.5 text-[12.5px]">
        {offered.flatMap(({ name, offers }) => offers.map((o) => ({ ...o, id: name + o.id }))).map(
          (o) =>
            o.letter && (
              <li key={o.id} className="flex items-center justify-between gap-3">
                <span className="text-muted">{o.name}</span>
                <Key>{o.letter.toUpperCase()}</Key>
              </li>
            ),
        )}
        {page && (
          <li className="flex items-center justify-between gap-3 border-b border-line pb-2.5 mb-2.5">
            <span className="text-muted">Back to the canvas</span>
            <Key>Esc</Key>
          </li>
        )}
        {PLACES.filter((p) => p.href(project)).map((p) => (
          <li key={p.key} className="flex items-center justify-between gap-3">
            <span className="text-muted">{p.label}</span>
            <span className="flex gap-1">
              <Key>G</Key>
              <Key>{p.key.toUpperCase()}</Key>
            </span>
          </li>
        ))}
        <li className="flex items-center justify-between gap-3">
          <span className="text-muted">All spaces</span>
          <span className="flex gap-1">
            <Key>G</Key>
            <Key>D</Key>
          </span>
        </li>
        <li className="flex items-center justify-between gap-3">
          <span className="text-muted">The space before, the next one</span>
          <span className="flex gap-1">
            <Key>[</Key>
            <Key>]</Key>
          </span>
        </li>
        <li className="flex items-center justify-between gap-3">
          <span className="text-muted">A space by its number</span>
          <Key>{`${deskKey(0)} to ${deskKey(8)}`}</Key>
        </li>
        <li className="flex items-center justify-between gap-3">
          <span className="text-muted">Search or ask</span>
          <Key>⌘K</Key>
        </li>
        <li className="flex items-center justify-between gap-3">
          <span className="text-muted">The agents</span>
          <Key>⌘J</Key>
        </li>
        <li className="flex items-center justify-between gap-3">
          <span className="text-muted">These shortcuts</span>
          <Key>?</Key>
        </li>
      </ul>
      {!project && <p className="mt-3 text-[11.5px] text-subtle">In a project, G then P, S, V, L or M goes to its canvas, secrets, previews, logs or metrics.</p>}
    </DialogSheet>
  );
}

function Key({ children }: { children: string }) {
  return <kbd className="inline-grid h-[20px] min-w-[20px] place-items-center rounded-[5px] border border-line-2 bg-fg/[0.03] px-1 font-sans text-[11px] text-muted">{children}</kbd>;
}
