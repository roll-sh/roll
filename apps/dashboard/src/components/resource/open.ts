import { createContext, useContext } from "react";
import type { WorkspaceProject } from "@/lib/workspace-api";
import type { Action, Can, PageCard } from "./page";

/** A service that uses what's open, and the environment that's live. */
export type User = { id: string; name: string; environment: string };
type Open = {
  card: PageCard;
  project: WorkspaceProject;
  can: Can;
  /** The project's services that link it. */
  usedBy: readonly User[];
  /** What the canvas does with any card: pin it, take it off. */
  actions: readonly Action[];
  close: () => void;
  /** Takes the card off the canvas; its resource stays. */
  remove?: () => void;
};
/** In a file of its own: made again with a component's file, a page that's open in development would lose its card. */
export const OpenCard = createContext<Open | null>(null);
/** The card a page was opened from, for whatever part of the page asks. */
export function useOpenCard() {
  const open = useContext(OpenCard);
  if (!open) throw new Error("useOpenCard is for the page of an opened card");
  return open;
}
