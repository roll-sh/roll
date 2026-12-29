import { Suspense } from "react";
import type { Service } from "@/lib/apps-api";
import type { Repo } from "@/lib/code-api";
import type { Upstream } from "@/lib/mcp-gateway-api";
import type { WorkspaceProject } from "@/lib/workspace-api";
import type { Staged } from "@/lib/workspace-store";
import type { UpstreamStart } from "../access/mcp-upstream-admin";
import type { ServicePreset } from "../apps/new-service";
import type { CiProject } from "../ci/ci-setup";
import { MakeDialog, MakeLoading } from "./make-dialog";
import { CiSheet, NewMcpServerSheet, NewRepoSheet, NewServiceSheet } from "./make-sheets";
import { StagedSheet } from "./staged-sheet";

type Spot = { x: number; y: number };

/** What's being made on the canvas, and where its card goes. */
export type Making =
  | { what: "repo"; at: Spot }
  | { what: "service"; at: Spot; /** What it was asked for with, from a card or Add. */ preset?: ServicePreset }
  | { what: "mcp"; at: Spot; /** What was typed or picked in Add. */ start?: UpstreamStart }
  /** A repository's CI; without a spot its card goes beside what the repository runs. */
  | { what: "ci"; at: Spot }
  /** A resource whose card is there already: its name, before it's made. */
  | { what: "staged"; staged: Staged; /** The service it's linked to once made. */ linked?: string };

const LABEL = { repo: "Add a repository", service: "New service", mcp: "Add an MCP server", ci: "CI", staged: "New resource" } as const;

/** The canvas's one popup for making things: whichever `making` says. */
export function MakePopup({
  project,
  making,
  open,
  onClose,
  onExited,
  finalFocus,
  onRepo,
  onMcp,
  onService,
  onImported,
  onRename,
  onRemove,
  onCreate,
  ci,
}: {
  project: WorkspaceProject;
  making: Making;
  open: boolean;
  onClose: () => void;
  onExited: () => void;
  /** What has the keyboard once it has closed. */
  finalFocus?: () => HTMLElement | null;
  onRepo: (r: Repo) => void;
  onMcp: (u: Upstream, at: Spot) => Promise<void>;
  onService: (s: Service, at: Spot) => void;
  /** New service made several at once (a compose file, a platform's import). */
  onImported: () => void;
  onRename: (id: string, name: string) => void;
  onRemove: (id: string) => void;
  onCreate: (id: string) => void;
  /** Whose GitHub, and what the canvas does with a repository of it. */
  ci: CiProject & { owners: readonly string[] };
}) {
  return (
    <MakeDialog open={open} label={LABEL[making.what]} width={making.what === "staged" ? 400 : undefined} onClose={onClose} onExited={onExited} finalFocus={finalFocus}>
      <Suspense fallback={<MakeLoading title={LABEL[making.what]} onClose={onClose} />}>
        {making.what === "repo" ? (
          <NewRepoSheet project={project} spot={making.at} onClose={onClose} onAdded={onRepo} />
        ) : making.what === "service" ? (
          <NewServiceSheet project={project} spot={making.at} preset={making.preset} onClose={onClose} onImported={onImported} onCreated={(s) => onService(s, making.at)} />
        ) : making.what === "mcp" ? (
          <NewMcpServerSheet project={project} start={making.start} onClose={onClose} onMade={(u) => onMcp(u, making.at)} />
        ) : making.what === "ci" ? (
          <CiSheet owners={ci.owners} returnTo={`/dashboard/projects/${project.id}?add=ci`} project={ci} onClose={onClose} />
        ) : (
          <StagedSheet
            staged={making.staged}
            linked={making.linked}
            onClose={onClose}
            onRename={(name) => onRename(making.staged.id, name)}
            onRemove={() => onRemove(making.staged.id)}
            onCreate={() => onCreate(making.staged.id)}
          />
        )}
      </Suspense>
    </MakeDialog>
  );
}
