import { useKnown } from "@/lib/known";
import { callQuiet } from "@/lib/roll-api";

/** Who opened something, as the server wrote it down. Never what was in it. */
export type Row = { id: string; at: number; count: number; how: string; /** Which one, for whoever may open it. */ item?: string | null; items: number | null; refused: boolean; by: { kind: string; name: string | null } };
export type Answer = { rows: Row[]; next: string | null };
export const FEW = 5;
export const readOpened = (path: string, limit: number, cursor?: string) => callQuiet<Answer>(`${path}/opened?limit=${limit}${cursor ? `&cursor=${encodeURIComponent(cursor)}` : ""}`);

/** Whether the server writes down who opens what's stored at `path`: only once it has shown its list. One from before that has none. */
export const useKeepsOpened = (path: string | null) => !!useKnown<Answer>(path && `${path}/opened`, { read: () => readOpened(path!, FEW) }).value;
