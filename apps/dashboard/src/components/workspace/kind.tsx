import { Boxes, Cable, CirclePlay, Database, GitBranch, Inbox, ListChecks, Package, Server, TextSearch, Waves, Zap, type LucideIcon } from "lucide-react";
import type { ResourceKind } from "@/lib/workspace-api";

export const KIND_ICON: Record<ResourceKind, LucideIcon> = {
  postgres: Database,
  redis: Zap,
  sqlite: Database,
  mysql: Database,
  nosql: Boxes,
  search: TextSearch,
  stream: Waves,
  bucket: Package,
  queue: Inbox,
  tasks: ListChecks,
  repo: GitBranch,
  service: Server,
  mcp_upstream: Cable,
  ci: CirclePlay,
};

/** The family a kind belongs to, as on the marketing pages: `data-family` sets its colour (`--family`, globals.css). */
export const KIND_FAMILY: Record<ResourceKind, "data" | "build" | "messaging" | "platform"> = {
  postgres: "data",
  redis: "data",
  sqlite: "data",
  mysql: "data",
  nosql: "data",
  search: "data",
  bucket: "data",
  stream: "messaging",
  queue: "messaging",
  tasks: "messaging",
  repo: "build",
  service: "build",
  mcp_upstream: "platform",
  ci: "build",
};

/** A resource kind's icon on a tile of its family's colour. */
export function KindTile({ kind, size = 24 }: { kind: ResourceKind; size?: number }) {
  const Icon = KIND_ICON[kind];
  return (
    <span
      data-family={KIND_FAMILY[kind]}
      className="grid shrink-0 place-items-center border border-[color-mix(in_oklab,var(--family)_24%,var(--raised))] bg-[color-mix(in_oklab,var(--family)_13%,var(--raised))] text-(--family)"
      style={{ width: size, height: size, borderRadius: size > 26 ? size * 0.28 : 6 }}
    >
      <Icon size={Math.max(14, Math.round(size * 0.48))} strokeWidth={1.75} />
    </span>
  );
}
