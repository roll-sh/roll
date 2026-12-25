import { createContext, useContext } from "react";
import type { CreatedKey } from "@/lib/storage-api";

/** Connect, wherever it's opened from, and the keys made while it's open: their secrets are nowhere else. */
export type Desk = { open: boolean; set: (open: boolean) => void; made: Readonly<Record<string, CreatedKey>>; /** Said by whatever shows them, and it answers how to stop: their secrets go with the last one. */ watch: () => () => void; /** Makes one for the open bucket, and Connect shows it. */ make: (name: string, write: boolean, /** It's made where its ways in show already: whether they still do, of this bucket. */ here?: () => boolean) => Promise<void>; /** The one Connect is about, by its id. */ picked: string; pick: (id: string) => void; /** A branch is being named. */ branching: boolean; setBranching: (on: boolean) => void };
// Alone in its file: made again when another file changes in development, it would be lost to the open page.
export const DeskHere = createContext<Desk | null>(null);
export function useDesk() {
  const desk = useContext(DeskHere);
  if (!desk) throw new Error("useDesk is for the bucket's own page");
  return desk;
}
