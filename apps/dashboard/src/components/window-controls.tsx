import { ArrowLeft, ArrowRight, PanelLeft } from "lucide-react";
import { useEffect, useSyncExternalStore, type ReactNode } from "react";
import { sidebarHidden, toggleSidebar } from "@/lib/desktop-frame";

/** The Navigation API (Chromium has it, and only the desktop app shows these): whether there's a
 *  page behind and ahead, across full page loads too, which the router's own history can't say. */
interface Navigation extends EventTarget {
  canGoBack: boolean;
  canGoForward: boolean;
}
const nav = () => (typeof window === "undefined" ? undefined : (window as Window & { navigation?: Navigation }).navigation);

const subscribe = (fn: () => void) => {
  const n = nav();
  n?.addEventListener("currententrychange", fn);
  return () => n?.removeEventListener("currententrychange", fn);
};
const useCan = (key: "canGoBack" | "canGoForward") => useSyncExternalStore(subscribe, () => nav()?.[key] ?? false, () => false);

/**
 * The desktop app's own controls beside the traffic lights: the sidebar's toggle (⌘B, where there's
 * a dashboard sidebar), Back and Forward. They stay put while pages, and the sidebar, come and go
 * under them. Only the desktop app loads this (routes/__root.tsx); a browser has its own.
 */
export function WindowControls() {
  const back = useCan("canGoBack");
  const forward = useCan("canGoForward");
  const hidden = useSyncExternalStore(sidebarHidden.subscribe, sidebarHidden.get, () => false);
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      // The agents' ⌘B is their threads sidebar, an editor's is bold: they prevent it first.
      if (!(e.metaKey || e.ctrlKey) || e.altKey || e.shiftKey || e.defaultPrevented || e.key.toLowerCase() !== "b") return;
      if (!document.querySelector("[data-shell]") || (e.target as HTMLElement | null)?.closest?.(".xterm, [contenteditable=true]")) return;
      e.preventDefault();
      toggleSidebar();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, []);
  return (
    <div className="window-controls" data-agents data-layer>
      <Control label={`${hidden ? "Show" : "Hide"} sidebar (⌘B)`} onClick={toggleSidebar} className="window-sidebar-toggle">
        <PanelLeft className="size-4" strokeWidth={1.5} />
      </Control>
      <Control label="Back (⌘[)" onClick={() => window.history.back()} disabled={!back}>
        <ArrowLeft className="size-4" strokeWidth={1.5} />
      </Control>
      <Control label="Forward (⌘])" onClick={() => window.history.forward()} disabled={!forward}>
        <ArrowRight className="size-4" strokeWidth={1.5} />
      </Control>
    </div>
  );
}

function Control({ label, onClick, disabled, className = "", children }: { label: string; onClick: () => void; disabled?: boolean; className?: string; children: ReactNode }) {
  return (
    <button
      type="button"
      aria-label={label}
      title={label}
      onClick={onClick}
      disabled={disabled}
      className={`grid size-7 place-items-center rounded-md text-muted transition-colors duration-150 hover:bg-fg/[0.07] hover:text-fg active:bg-fg/[0.11] disabled:pointer-events-none disabled:opacity-35 ${className}`}
    >
      {children}
    </button>
  );
}
