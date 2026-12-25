import { Search } from "lucide-react";
import { useMemo, useState } from "react";
import { ACTION_HELP, accessApi, ACTIONS, onlyThere, productName, reachWhy, type Action, type Never, type Reach } from "@/lib/access-api";
import { DO_TO, neverSaid } from "@/lib/access-words";
import { askedAbout, findThings, thingKind, thingsOf, type Thing } from "@/lib/access-things";
import { errorText } from "@/lib/error-text";
import { useWorkspace } from "@/lib/workspace-store";
import { Link } from "../link";
import { ErrorNote, input, Panel, primary } from "../ui";
import { Find, FoundThing } from "./find";
import { useNames, type Person } from "./names";
import { relative } from "./shell";
import { useProducts } from "./use-products";

const NOBODY: Person[] = [];
const KIND_SAID: Record<Reach["lines"][number]["kind"], string> = { operator: "", admin: "admin", person: "person", everyone: "", token: "token", oauth: "connected app", machine_client: "machine", enterprise_app: "company's app", workload: "running app" };
const list = new Intl.ListFormat("en-US");
const inThose = (n: Never) => `In ${list.format(n.environments!)} ${n.agents_only ? "agents may not." : "nobody may, only the server's own admin token."}`;

/** "Who can…": every principal that can do one action on one thing (`GET /v1/access/reach`), picked by its name. */
export function WhoCan() {
  const products = useProducts().filter((p) => p !== "*");
  const ws = useWorkspace();
  const names = useNames(NOBODY);
  const things = useMemo(() => thingsOf(ws.inventory.values(), ws.projects, products), [ws.inventory, ws.projects, products.join()]);
  const [product, setProduct] = useState("");
  const [typed, setTyped] = useState("");
  // The one picked from the list: two can have the same name.
  const [picked, setPicked] = useState<Thing | null>(null);
  const [action, setAction] = useState<Action>("write");
  const [environment, setEnvironment] = useState("");
  const [reach, setReach] = useState<Reach | null>(null);
  // Asked about no environment in particular: where a guardrail holds only in some, those are said apart.
  const [there, setThere] = useState<Never[]>([]);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const about = picked ? { product: picked.product, resource: picked.id } : askedAbout(things, product, typed);
  const target = about && "product" in about ? about : null;
  const ask = async (after?: string) => {
    if (!target) return;
    setError(null);
    setBusy(true);
    try {
      const at = (target.resource && environment.trim()) || undefined;
      const [page, policy] = await Promise.all([accessApi.whoCan({ ...target, action, environment: at, after }), at || after ? null : accessApi.policy().catch(() => null)]);
      if (!after) setThere(onlyThere(policy?.never ?? [], { ...target, action }, ws.projects));
      setReach((prev) => (after && prev ? { ...page, lines: [...prev.lines, ...page.lines] } : page));
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };
  return (
    <Panel title="Who can…">
      <form
        className="flex flex-wrap items-center gap-2 px-5 py-3"
        onSubmit={(e) => {
          e.preventDefault();
          void ask();
        }}
      >
        <select aria-label="Action" value={action} onChange={(e) => setAction(e.target.value as Action)} className={input}>
          {ACTIONS.map((a) => (
            <option key={a} value={a}>
              {DO_TO[a]}
            </option>
          ))}
        </select>
        <select
          aria-label="Kind"
          value={product}
          onChange={(e) => {
            setProduct(e.target.value);
            if (picked && e.target.value && picked.product !== e.target.value) {
              setPicked(null);
              setTyped("");
            }
          }}
          className={input}
        >
          <option value="">Any kind</option>
          {products.map((p) => (
            <option key={p} value={p}>
              {productName(p)}
            </option>
          ))}
        </select>
        <PickThing
          things={product ? things.filter((t) => t.product === product) : things}
          typed={typed}
          picked={picked}
          placeholder={product ? `All of ${productName(product)}, or one by name` : "Name of a database, app, project…"}
          onType={(t) => {
            setTyped(t);
            setPicked(null);
          }}
          onPick={(t) => {
            setTyped(t.name);
            setPicked(t);
          }}
        />
        {target?.resource && <input aria-label="Environment" value={environment} onChange={(e) => setEnvironment(e.target.value)} placeholder="any environment" className={`${input} w-36`} />}
        <button type="submit" disabled={busy || !target} className={primary}>
          <Search size={14} strokeWidth={1.5} />
          {busy ? <span className="shimmer">Asking…</span> : "Ask"}
        </button>
        <p className="w-full text-[12px] text-subtle">{about && "problem" in about ? `${about.problem}.` : `${ACTION_HELP[action]}.`}</p>
      </form>
      {error && (
        <div className="px-5 pb-3">
          <ErrorNote error={error} />
        </div>
      )}
      {reach && (
        <>
          {reach.people && <p className="px-5 pb-2 text-[12px] text-muted">{reach.people}.</p>}
          {reach.never ? (
            <p className="px-5 pb-2 text-[12px] text-muted">Only the server&apos;s own admin token can: the policy says nobody may {neverSaid(reach.never.entry, names)}.</p>
          ) : (
            there.length > 0 && <p className="px-5 pb-2 text-[12px] text-muted">{there.map(inThose).join(" ")} Elsewhere:</p>
          )}
          {reach.agents_never && <p className="px-5 pb-2 text-[12px] text-muted">Agents can&apos;t: the policy says nobody may {neverSaid(reach.agents_never.entry, names)}.</p>}
          <ul className="divide-y divide-line border-t border-line">
            {reach.lines.map((l) => (
              <li key={l.id} className="flex flex-wrap items-baseline gap-x-3 gap-y-0.5 px-5 py-2 text-[12px]">
                <span className={l.outcome === "allow" ? "w-10 shrink-0 text-fg" : "w-10 shrink-0 text-muted"}>{l.outcome === "allow" ? "can" : l.outcome === "ask" ? "asks" : l.outcome}</span>
                {l.id.startsWith("tok_") ? (
                  <Link href={`/dashboard/access/tokens/${encodeURIComponent(l.id)}`} className="text-[13px] font-medium hover:underline">
                    {l.name}
                  </Link>
                ) : (
                  <span className="text-[13px] font-medium">{l.kind === "person" || l.kind === "admin" ? (l.handle ?? l.id) : l.name}</span>
                )}
                {KIND_SAID[l.kind] && <span className="text-subtle">{KIND_SAID[l.kind]}</span>}
                {l.handle && l.kind !== "person" && l.kind !== "admin" && <span className="text-muted">as {l.handle}</span>}
                <span className="min-w-0 grow text-muted">{reachWhy(l, names)}</span>
                {l.expires_at !== undefined && <span className="text-muted">expires {relative(l.expires_at)}</span>}
                {l.kind !== "operator" && l.kind !== "admin" && l.kind !== "person" && l.kind !== "everyone" && (
                  <span className="text-muted">used {relative(l.last_used_at ?? null)}</span>
                )}
              </li>
            ))}
            {reach.lines.length === 0 && <li className="px-5 py-3 text-[12px] text-muted">Nobody you may see can.</li>}
          </ul>
          {reach.next && (
            <button onClick={() => void ask(reach.next ?? undefined)} disabled={busy} className="block w-full border-t border-line px-5 py-2 text-left text-[12px] text-accent hover:underline">
              {reach.total - reach.lines.length} more
            </button>
          )}
        </>
      )}
    </Panel>
  );
}

/** A field that finds a thing by name as it's typed; what's typed stands as it is when nothing is picked (a pasted id). */
function PickThing({ things, typed, picked, placeholder, onType, onPick }: { things: Thing[]; typed: string; picked: Thing | null; placeholder: string; onType: (t: string) => void; onPick: (t: Thing) => void }) {
  return (
    <Find
      label="What"
      list="What you can see"
      // After a pick the field holds its name: opening it again offers everything, not only itself.
      found={findThings(things, picked ? "" : typed)}
      typed={typed}
      placeholder={placeholder}
      onType={onType}
      onPick={onPick}
      keyOf={(t) => `${t.product}:${t.kind ?? ""}:${t.id}`}
      aside={picked && thingKind(picked)}
      className="min-w-56 flex-1"
    >
      {(t) => <FoundThing t={t} />}
    </Find>
  );
}
