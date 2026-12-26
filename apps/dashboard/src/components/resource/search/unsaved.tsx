import { draftAt, keepDraft, useDraftAt } from "@/lib/drafts";
import type { Hit } from "./documents-view";

/** What somebody typed: `hit` is the document as it was when they began, and a new one has none. */
export type Typed = { hit?: Hit; id?: string; text: string };
/** Keeps what's typed. Without it, it's saved or left: of what was `sent`, unless they typed on since. */
export type Keep = (typed?: Typed, sent?: string) => void;
/** `on`: what they were looking at. */
type All = Readonly<Record<string, Typed & { on: string }>>;

const NONE: All = {};
const under = (cluster: string) => `search-documents:${cluster}`;
const now = (cluster: string) => draftAt<All>(under(cluster)) ?? NONE;
const put = (cluster: string, all: All) => keepDraft(under(cluster), Object.keys(all).length ? all : undefined);

/** Documents somebody typed in and hasn't saved, by `hitKey`. Opening another one, or searching for something else, leaves them as they are until they're saved or left. */
export function useUnsavedDocuments(cluster: string, on: string) {
  const all = useDraftAt<All>(under(cluster)) ?? NONE;
  const keep = (key: string, to?: Typed, sent?: string) => {
    const { [key]: was, ...others } = now(cluster);
    if (to) put(cluster, { ...now(cluster), [key]: { ...to, on } });
    else if (was && (sent === undefined || sent === was.text)) put(cluster, others);
  };
  return { all, keep, here: Object.keys(all).filter((k) => all[k].on === on) };
}

/** Its documents are gone, those of one index or all of them. */
export function forgetDocuments(cluster: string, index?: string) {
  put(cluster, Object.fromEntries(Object.entries(now(cluster)).filter(([, t]) => index && t.on !== index && t.hit?._index !== index)));
}

/** Leads to what isn't saved, one after the other: its row may not be among these any more. */
export function NotSaved({ here, current, open }: { here: string[]; /** The one that's open. */ current?: string; open: (key: string) => void }) {
  const others = here.filter((k) => k !== current);
  if (!others.length) return null;
  return (
    <button type="button" className="ns-follow" title="Open it" onClick={() => open(here[(here.indexOf(current ?? "") + 1) % here.length])}>
      {others.length} not saved
    </button>
  );
}
