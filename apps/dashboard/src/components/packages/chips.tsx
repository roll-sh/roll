import { Box, Container, Cpu, ShipWheel, type LucideIcon } from "lucide-react";
import type { PackageKind, VersionKind } from "@/lib/packages-api";

/** A package's kind and a tag, small enough for a repo's page (`shared.tsx` re-exports them). */

const KIND_ICON: Record<PackageKind, LucideIcon> = { container: Container, helm: ShipWheel, wasm: Cpu, artifact: Box };

/** A package's kind as an icon: a container, a chart's helm, a module, or a plain artifact. */
export function KindIcon({ kind, className = "size-4" }: { kind: PackageKind | VersionKind; className?: string }) {
  const Icon = kind === "image" || kind === "index" ? Container : (KIND_ICON[kind as PackageKind] ?? Box);
  return <Icon className={`shrink-0 ${className}`} />;
}

/** A tag, as it's typed after the colon. */
export function TagChip({ tag, latest = false }: { tag: string; latest?: boolean }) {
  return (
    <span
      title={tag}
      className={`inline-block max-w-[16rem] truncate rounded-md border px-1.5 py-px align-middle font-mono text-[12.5px] ${latest ? "border-accent/40 bg-accent/10 text-accent" : "border-line bg-panel-2 text-fg"}`}
    >
      {tag}
    </span>
  );
}
