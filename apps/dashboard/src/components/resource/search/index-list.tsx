import { useCallback, useMemo, type ReactNode } from "react";
import { Check, ChevronRight, Files, Layers } from "lucide-react";
import { useDraft } from "@/lib/drafts";
import { formatCount } from "@/lib/format-count";
import { formatBytes } from "@/lib/roll-api";
import { NamedList } from "../nosql/named-list";
import { useSearch } from "./data";
import { families, inOrder, isFamily, named, type Family, type Held, type Order } from "./indexes";

export const keyOf = (h: Held) => (h.stream ? "stream " : "") + h.name;
export const documents = (n: number) => `${formatCount(n)} ${n === 1 ? "document" : "documents"}`;

/** What isn't as it should be about one, else what it is. */
function says(h: Held) {
  if (h.closed) return "Closed";
  if (h.health === "red") return <b>Red: a part of it can&apos;t be read</b>;
  return [h.stream && `Data stream, ${h.parts.length} ${h.parts.length === 1 ? "index" : "indexes"}`, h.health === "yellow" && "Yellow, and safe"].filter(Boolean).join(" · ");
}

type Row = { held: Held; /** The beginning of the family it's shown in. */ under?: string } | { family: Family; open: boolean };
const of = (r: Row) => ("family" in r ? r.family : r.held);
const rowId = (r: Row) => ("family" in r ? "family " + r.family.beginning : keyOf(r.held));

/** What isn't as it should be about those that belong together, else how many they are. */
function saysOf(f: Family) {
  const red = f.of.filter((h) => h.health === "red" && !h.closed).length;
  return red ? <b>{`${red} of ${f.of.length} indexes red`}</b> : `${formatCount(f.of.length)} indexes`;
}

/** Indexes by name and size, a data stream as one, found by a part of a name. Never one of their documents. */
export function IndexList({ indexes, value, pick, by = "size", small, children }: { indexes: readonly Held[]; /** The open one. */ value?: Held; pick: (h: Held) => void; by?: Order; small?: boolean; children?: (term: string) => ReactNode }) {
  const { cluster } = useSearch();
  const groups = useMemo(() => families(indexes, by), [indexes, by]);
  const [opened, open] = useDraft<string[]>(`search:families:${cluster.id}${small && value ? " " + keyOf(value) : ""}`, () => groups.flatMap((g) => (isFamily(g) && value && g.of.includes(value) ? [g.beginning] : [])));
  const rows = useMemo(
    () =>
      groups.flatMap((g): Row[] => {
        if (!isFamily(g)) return [{ held: g }];
        const shows = opened.includes(g.beginning);
        return [{ family: g, open: shows }, ...(shows ? g.of.map((held) => ({ held, under: g.beginning })) : [])];
      }),
    [groups, opened],
  );
  // A part of a name finds every one, also those in what's closed.
  const find = useCallback((all: readonly Row[], term: string) => (term.trim() ? named(inOrder(indexes, by), term).map((held) => ({ held })) : all), [indexes, by]);
  const measure = (r: Row) => (by === "docs" ? of(r).docs : of(r).bytes);
  return (
    <NamedList
      items={rows}
      id={rowId}
      named={find}
      value={value && keyOf(value)}
      pick={(r) => {
        if (!("family" in r)) return pick(r.held);
        const { beginning } = r.family;
        open(r.open ? opened.filter((o) => o !== beginning) : [...opened, beginning]);
      }}
      label="Indexes"
      finds="Find an index"
      none={indexes.length ? "No index has that name" : "No indexes here"}
      small={small}
      measure={measure}
      row={(r, _, most) => {
        const at = of(r);
        const family = "family" in r;
        const Icon = family ? ChevronRight : r.held.stream ? Layers : Files;
        return (
          <>
            <Icon data-family={family ? (r.open ? "open" : "") : undefined} data-under={(!family && r.under) || undefined} />
            {family ? (
              <span title={`Every index that begins with ${r.family.beginning}`}>
                {r.family.beginning}
                <i>…</i>
                <i className="sr-only">{r.open ? " Unfolded" : " Folded"}</i>
              </span>
            ) : (
              <span title={r.held.name}>
                {/* The beginning stands over them, and what tells them apart is what follows. */}
                {r.under && <i className="sr-only">{r.under}</i>}
                {r.held.name.slice(r.under?.length ?? 0)}
              </span>
            )}
            {small ? (
              <small>{family ? `${r.family.of.length} indexes` : value && keyOf(r.held) === keyOf(value) ? <Check /> : formatBytes(at.bytes)}</small>
            ) : (
              <>
                <small className="ns-columns">{family ? saysOf(r.family) : says(r.held)}</small>
                <small>{documents(at.docs)}</small>
                <em>
                  <i style={{ transform: `scaleX(${measure(r) / most})` }} />
                </em>
                <small>{formatBytes(at.bytes)}</small>
                {!family && <ChevronRight />}
              </>
            )}
          </>
        );
      }}
    >
      {children}
    </NamedList>
  );
}
