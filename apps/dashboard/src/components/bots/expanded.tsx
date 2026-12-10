import { useLocation, useNavigate } from "@tanstack/react-router";
import { Minimize2 } from "lucide-react";
import { Fragment, type ReactNode } from "react";
import { shrinkTeammate, type PanelView } from "@/lib/bots-panel";
import { ghost } from "./app-ui";

/**
 * The crumb of the teammate panel's expanded pages (`/dashboard/bots/…`): "Bots" (the sidebar's section;
 * no page of its own) and what's shown.
 */
export function BotsCrumb({ parts }: { parts: ReactNode[] }) {
  return (
    <span className="flex min-w-0 items-center gap-1.5">
      <span className="shrink-0 text-muted">Bots</span>
      {parts.map((p, i) => (
        <Fragment key={i}>
          <span className="text-line-3">/</span>
          <span className={i === parts.length - 1 ? "truncate" : "shrink-0 text-muted"}>{p}</span>
        </Fragment>
      ))}
    </span>
  );
}

/**
 * Shrink an expanded page back into the panel beside the page it was opened from (or Home, for a
 * link that landed here): the panel opens on the same thing.
 */
export function ShrinkButton({ view }: { view: PanelView }) {
  const navigate = useNavigate();
  const here = useLocation({ select: (l) => l.pathname + (l.searchStr ?? "") });
  return (
    <button type="button" onClick={() => shrinkTeammate(view, here, (href) => void navigate({ href }))} aria-label="Shrink" title="Back into the panel beside the page" className={ghost}>
      <Minimize2 className="size-3.5" />
      <span className="max-sm:hidden">Shrink</span>
    </button>
  );
}
