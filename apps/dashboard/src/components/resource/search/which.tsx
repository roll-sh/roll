import { useMemo, useState } from "react";
import { ChevronDown } from "lucide-react";
import { Popover, PopoverPopup, PopoverTrigger } from "@/components/agents/ui/popover";
import { useIndexes, useSearch } from "./data";
import { Heard } from "../states";
import { IndexList } from "./index-list";
import { gathered, inOrder } from "./indexes";
import "./discover.css";

/** Which index, or several by a pattern. */
export function Which({ view, visit, one }: { view: string; visit: (view: string) => void; /** Only one at a time, never a pattern. */ one?: boolean }) {
  const { cluster: c } = useSearch();
  const { value } = useIndexes(c);
  const [open, show] = useState(false);
  const all = useMemo(() => (value ? inOrder(gathered(value), "size").filter((h) => !h.system && !h.closed) : []), [value]);
  return (
    <Popover open={open} onOpenChange={show}>
      <PopoverTrigger className="rp-place ns-table" title={one ? "Another index" : "Another index, or several"}>
        {view}
        <ChevronDown />
      </PopoverTrigger>
      <PopoverPopup align="start" className="ns-pick ns-pick-table">
        <IndexList small indexes={all} value={all.find((h) => h.name === view)} pick={(h) => (show(false), visit(h.name))}>
          {one ? undefined : (term) => <Several term={term} names={all.map((h) => h.name)} visit={(v) => (show(false), visit(v))} />}
        </IndexList>
      </PopoverPopup>
    </Popover>
  );
}

/** What's typed as a pattern: everything that begins with it. */
export function Several({ term, names, visit }: { term: string; names: readonly string[]; visit: (view: string) => void }) {
  const said = term.trim();
  if (!said || /[\s#?/\\"<>|]/.test(said)) return null;
  const pattern = /[*,]/.test(said) || (names.includes(said) && !names.some((n) => n !== said && n.startsWith(said))) ? said : `${said}*`;
  const exact = !names.includes(said) && !/[*,]/.test(said);
  return (
    <div className="se-several" data-other="">
      {pattern !== said || !names.includes(said) ? (
        <button onClick={() => visit(pattern)}>
          Look in all of <b>{pattern}</b>
        </button>
      ) : null}
      {exact && (
        <button onClick={() => visit(said)}>
          Look in the alias <b>{said}</b>
        </button>
      )}
    </div>
  );
}

/** Where nothing is chosen yet: what it's for, and every index. */
export function Begin({ title, says, visit }: { title: string; says: string; visit: (index: string) => void }) {
  const { cluster: c } = useSearch();
  const heard = useIndexes(c);
  return (
    <div className="se-begin">
      <header>
        <div>
          <h2>{title}</h2>
          <p>{says}</p>
        </div>
      </header>
      <Heard of={heard} what="its indexes">
        {(value) => <IndexList indexes={inOrder(gathered(value), "size").filter((h) => !h.system && !h.closed)} pick={(h) => visit(h.name)} />}
      </Heard>
    </div>
  );
}
