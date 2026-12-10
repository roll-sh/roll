import { Search } from "lucide-react";
import { useState } from "react";
import { accessApi, ACTIONS, PRODUCTS, productName, reachWhy, type Action, type Reach } from "@/lib/access-api";
import { Link } from "../link";
import { ErrorNote, input, Panel, primary } from "../ui";
import { relative } from "./shell";

/** "Who can…": every principal that can do one action on one resource (`GET /v1/access/reach`). */
export function WhoCan() {
  const [product, setProduct] = useState("postgres");
  const [resource, setResource] = useState("");
  const [action, setAction] = useState<Action>("write");
  const [environment, setEnvironment] = useState("");
  const [reach, setReach] = useState<Reach | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const ask = async (after?: string) => {
    setError(null);
    setBusy(true);
    try {
      const page = await accessApi.whoCan({ product, resource: resource.trim() || undefined, action, environment: environment.trim() || undefined, after });
      setReach((prev) => (after && prev ? { ...page, lines: [...prev.lines, ...page.lines] } : page));
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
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
            <option key={a}>{a}</option>
          ))}
        </select>
        <select aria-label="Product" value={product} onChange={(e) => setProduct(e.target.value)} className={input}>
          {PRODUCTS.map((p) => (
            <option key={p} value={p}>
              {productName(p)}
            </option>
          ))}
        </select>
        <input aria-label="Resource" value={resource} onChange={(e) => setResource(e.target.value)} placeholder="resource id" className={`${input} min-w-40 flex-1 font-mono`} />
        <input aria-label="Environment" value={environment} onChange={(e) => setEnvironment(e.target.value)} placeholder="environment" className={`${input} w-32`} />
        <button type="submit" disabled={busy} className={primary}>
          <Search size={14} strokeWidth={1.5} />
          {busy ? <span className="shimmer">Asking…</span> : "Ask"}
        </button>
      </form>
      {error && (
        <div className="px-5 pb-3">
          <ErrorNote error={error} />
        </div>
      )}
      {reach && (
        <>
          {reach.people && <p className="px-5 pb-2 text-[12px] text-muted">{reach.people}.</p>}
          {reach.never && <p className="px-5 pb-2 text-[12px] text-muted">Guardrail {reach.never.index + 1} ({reach.never.text}) refuses it for everyone but the operator&apos;s token: they aren&apos;t listed.</p>}
          {reach.agents_never && <p className="px-5 pb-2 text-[12px] text-muted">Guardrail {reach.agents_never.index + 1} ({reach.agents_never.text}) refuses it to agents through MCP.</p>}
          <ul className="divide-y divide-line border-t border-line">
            {reach.lines.map((l) => (
              <li key={l.id} className="flex flex-wrap items-baseline gap-x-3 gap-y-0.5 px-5 py-2 text-[12px]">
                <span className={l.outcome === "allow" ? "w-10 text-fg" : "w-10 text-muted"}>{l.outcome}</span>
                {l.id.startsWith("tok_") ? (
                  <Link href={`/dashboard/access/tokens/${encodeURIComponent(l.id)}`} className="text-[13px] font-medium hover:underline">
                    {l.name}
                  </Link>
                ) : (
                  <span className="text-[13px] font-medium">{l.kind === "person" || l.kind === "admin" ? (l.handle ?? l.id) : l.name}</span>
                )}
                <span className="text-subtle">{l.kind.replace("_", " ")}</span>
                {l.handle && l.kind !== "person" && l.kind !== "admin" && <span className="text-muted">as {l.handle}</span>}
                <span className="min-w-0 flex-1 text-muted">{reachWhy(l)}</span>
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
