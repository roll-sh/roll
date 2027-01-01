import type { ResourceView } from "@/lib/workspace-resources";
import type { Staged } from "@/lib/workspace-store";

/** A card on the canvas: what's in the project, what's only asked for so far, or its secrets. */
export type Card =
  /** `addedAt`: when it was put on this canvas (a card placed just now ripples as it lands). */
  | { type: "placed"; key: string; x: number; y: number; view: ResourceView; addedAt?: number; /** Another project shares it: what its card says of that. */ from?: string }
  | { type: "staged"; key: string; x: number; y: number; staged: Staged }
  | { type: "secrets"; key: string; x: number; y: number };
