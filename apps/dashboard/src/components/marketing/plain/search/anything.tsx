import { useMemo, useState } from "react";
import { ArrowRight, Search } from "lucide-react";
import { Link } from "@/components/link";
import { PRODUCTS } from "@/lib/marketing";
import { FOCUS } from "../../nav-panels";
import { Ending, Heads } from "../kit";
import { search } from "./engine";

const DOCS = PRODUCTS.map((p) => ({ id: p.slug, name: p.name, about: `${p.what} ${p.insteadOf}` }));
const TRY = ["databse", "kafka", "backgroud jobs", "files"];

/** The last word: the same box, over everything roll has. What it finds is a link. */
export function Anything() {
  const [query, setQuery] = useState(TRY[0]);
  const found = useMemo(() => search(DOCS, query).hits.slice(0, 2), [query]);
  return (
    <Ending
      title="Now you look for something."
      lede="This one searches everything roll has."
      above={
        <div className="pl-se-any">
          <form role="search" onSubmit={(e) => e.preventDefault()} className="pl-se-box">
            <Search aria-hidden strokeWidth={2.25} />
            <input aria-label="Search roll" value={query} placeholder="What do you need?" autoComplete="off" autoCapitalize="off" spellCheck={false} enterKeyHint="search" onFocus={(e) => e.target.select()} onChange={(e) => setQuery(e.target.value)} />
          </form>
          <div role="group" aria-label="Try" className="pl-se-try">
            {TRY.map((t) => <button key={t} type="button" aria-pressed={t === query} onClick={() => setQuery(t)} className={FOCUS}>{t}</button>)}
          </div>
          <ul aria-label="Found" className="pl-se-links">
            {found.map(({ id }) => {
              const p = PRODUCTS.find((x) => x.slug === id)!;
              return (
                <li key={id}>
                  <Link href={`/products/${id}`} className={FOCUS}><b>{p.name}</b><span>{p.what}</span><ArrowRight aria-hidden /></Link>
                </li>
              );
            })}
            {!found.length && <li className="pl-se-none">{query.trim() ? "Nothing like that yet." : "Type anything."}</li>}
          </ul>
        </div>
      }
    >
      <Heads />
    </Ending>
  );
}
