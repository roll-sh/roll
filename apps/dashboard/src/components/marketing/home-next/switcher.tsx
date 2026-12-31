import { useNavigate } from "@tanstack/react-router";
import { useEffect } from "react";
import { Link } from "@/components/link";
import { FOCUS } from "../nav-panels";

const PAGES = [["Today", "/"], ["Proposal", "/next"]] as const;

/** To go back and forth between today's home page and the proposal, with a click or the keys 1 and 2. It goes with the choice. */
export function Switcher({ on }: { on: (typeof PAGES)[number][1] }) {
  const navigate = useNavigate();
  useEffect(() => {
    const press = (e: KeyboardEvent) => {
      const to = PAGES[Number(e.key) - 1]?.[1];
      if (!to || to === on || e.metaKey || e.ctrlKey || e.altKey || (e.target as Element).closest?.("input, textarea, [contenteditable]")) return;
      void navigate({ to });
    };
    window.addEventListener("keydown", press);
    return () => window.removeEventListener("keydown", press);
  }, [on, navigate]);
  return (
    <nav aria-label="Compare the home pages" className="pop fixed bottom-4 left-1/2 z-40 flex -translate-x-1/2 gap-1 rounded-full p-1 text-[13px] font-medium">
      {PAGES.map(([name, href], i) => (
        <Link
          key={href} href={href} aria-current={href === on ? "page" : undefined}
          className={`flex h-9 items-center gap-2 rounded-full px-3.5 text-muted hover:text-fg aria-[current=page]:bg-fg aria-[current=page]:text-bg ${FOCUS}`}
        >
          {name} <kbd className="font-mono text-[11px] opacity-60 max-sm:hidden">{i + 1}</kbd>
        </Link>
      ))}
    </nav>
  );
}
