import { ArrowLeft, ArrowRight, GitPullRequestArrow, Lock } from "lucide-react";
import { useEffect, useMemo, useState } from "react";
import { Link } from "@/components/link";
import type { CompareStatus, PromoteRow } from "@/lib/secrets-api";
import { defaultTicks, promoteSummary } from "@/lib/secrets-promote";
import { Select } from "../agents/ui/select";
import { FolderCrumbs } from "./folders";
import { ItemWhat } from "./requests";
import { secretsHref, useSecrets } from "./secrets-page";
import { button, card, ErrorNote, errorText, field, ghost, primary, Teach, useLoad, Warnings } from "./ui";
import { MaskedCompare, type Revealed } from "./value-compare";

const STATUS: Record<CompareStatus, { tone: string; promotable: boolean }> = {
  different: { tone: "text-soft", promotable: true },
  only_from: { tone: "text-soft", promotable: true },
  only_to: { tone: "text-subtle", promotable: false },
  same: { tone: "text-faint", promotable: false },
  hidden: { tone: "text-subtle", promotable: true },
};

/**
 * Compare two environments key by key (fingerprints decide; nothing is revealed), pick the keys,
 * review what promoting them would add and overwrite, and promote them as one change in the target
 * (a change request where it takes approvals). Keys that differ by design start unticked.
 */
export function CompareView() {
  const { api, standard, search, go, project, reloadEnvs } = useSecrets();
  const from = search.from && standard.some((e) => e.slug === search.from) ? search.from : standard[0]?.slug;
  const to = search.to && standard.some((e) => e.slug === search.to) ? search.to : standard.find((e) => e.slug !== from)?.slug;
  const path = search.path || "/";
  // A selection a promote started from (the folder's Promote): ticked as it is, straight to review.
  const named = useMemo(() => (search.keys ? search.keys.split(",").filter(Boolean) : undefined), [search.keys]);
  const pair = from && to && from !== to;
  const cmp = useLoad(() => (pair ? api.compare(from, to, path) : Promise.resolve(null)), [api, from, to, path]);
  // What promoting every differing key would do, with why some differ by design. Needs reveal in
  // `from` and write in `to`: without them there's nothing to promote.
  const plan = useLoad(() => (pair ? api.promotePlan(to, from, { path }) : Promise.resolve(null)), [api, from, to, path]);
  // Only this pair's plan: a failed load keeps the last one's data.
  const planned = plan.data && plan.data.from === from && plan.data.to === to && plan.data.path === path ? plan.data : null;
  const [picked, setPicked] = useState<Set<string>>(new Set());
  const [reviewing, setReviewing] = useState(false);
  const [done, setDone] = useState<{ text: string; warnings: string[] } | null>(null);

  const rows = cmp.data?.rows ?? [];
  const planRows = planned?.rows;
  const [showSame, setShowSame] = useState(false);
  const shown = rows.filter((r) => showSame || r.status !== "same");
  const byKey = useMemo(() => new Map((planRows ?? []).map((r) => [r.key, r])), [planRows]);
  useEffect(() => {
    if (!cmp.data || plan.loading) return;
    setPicked(defaultTicks(cmp.data.rows, planned?.rows ?? null, named));
    setReviewing(!!named?.length && !!planned);
  }, [cmp.data, planned, plan.loading, named]);
  const promotable = useMemo(() => rows.filter((r) => STATUS[r.status].promotable && (!planRows || byKey.has(r.key))), [rows, planRows, byKey]);
  const options = standard.map((e) => ({ value: e.slug, label: e.name }));
  const nav = (next: { from?: string; to?: string; path?: string }) => go({ view: "compare", from: next.from ?? from, to: next.to ?? to, path: (next.path ?? path) === "/" ? undefined : (next.path ?? path) }, true);
  const toName = standard.find((e) => e.slug === to)?.name ?? to ?? "";
  const fromName = standard.find((e) => e.slug === from)?.name ?? from ?? "";
  const reviewRows = (planRows ?? []).filter((r) => picked.has(r.key));
  const label = (status: CompareStatus) => (status === "only_from" ? `not in ${to}` : status === "only_to" ? `only in ${to}` : status === "different" ? "differs" : status === "hidden" ? "in both" : "same");

  if (standard.length < 2) return <Teach title="Compare needs two environments">Add another in Settings, then compare and promote keys between them.</Teach>;

  return (
    <div className="mx-auto max-w-5xl px-4 py-5">
      <div className="flex flex-wrap items-end gap-2">
        <label>
          <span className="mb-1 block text-[11px] font-medium text-subtle">From</span>
          <Select label="From" value={from ?? null} onChange={(v) => nav({ from: v })} options={options} className="w-44" />
        </label>
        <ArrowRight className="mb-2 size-4 text-muted" />
        <label>
          <span className="mb-1 block text-[11px] font-medium text-subtle">To</span>
          <Select label="To" value={to ?? null} onChange={(v) => nav({ to: v })} options={options} className="w-44" />
        </label>
        <span className="mb-1.5 ml-2">
          <FolderCrumbs path={path} onPath={(p) => nav({ path: p })} />
        </span>
        <label className="mb-1.5 ml-auto flex items-center gap-1.5 text-[12px] text-muted">
          <input type="checkbox" checked={showSame} onChange={(e) => setShowSame(e.target.checked)} className="accent-[var(--accent)]" />
          Show keys that match
        </label>
      </div>

      {from === to && <p className="mt-4 text-[12.5px] text-muted">Pick two different environments.</p>}
      <ErrorNote error={cmp.error} className="mt-4" />

      {cmp.data && !reviewing && (
        <>
          <div className="mt-4 overflow-hidden rounded-xl border border-line-2 bg-panel inset-shadow-highlight">
            <div className="flex items-center gap-3 border-b border-line px-3 py-2 text-[11px] font-medium text-subtle">
              <input
                type="checkbox"
                aria-label="Pick every key that would change"
                checked={promotable.length > 0 && promotable.every((r) => picked.has(r.key))}
                onChange={(e) => setPicked(new Set(e.target.checked ? promotable.map((r) => r.key) : []))}
                className="accent-[var(--accent)]"
              />
              <span className="min-w-24 flex-1">Key</span>
              <span className="hidden w-16 text-right sm:block">{from}</span>
              <span className="hidden w-16 text-right sm:block">{to}</span>
              <span className="w-24 text-right sm:w-32">Status</span>
            </div>
            {shown.length === 0 && <p className="px-3 py-6 text-center text-[12px] text-subtle">{rows.length ? "Every key matches." : "Neither environment has keys here."}</p>}
            {shown.map((r) => {
              const s = STATUS[r.status];
              const can = s.promotable && (!planRows || byKey.has(r.key));
              const why = byKey.get(r.key)?.per_environment;
              return (
                <label key={r.key} className={`flex items-center gap-3 border-t border-line px-3 py-1.5 text-[12.5px] first:border-t-0 ${can ? "cursor-pointer hover:bg-fg/[0.03]" : ""}`}>
                  <input
                    type="checkbox"
                    disabled={!can}
                    checked={picked.has(r.key)}
                    onChange={(e) =>
                      setPicked((p) => {
                        const n = new Set(p);
                        if (e.target.checked) n.add(r.key);
                        else n.delete(r.key);
                        return n;
                      })
                    }
                    className="accent-[var(--accent)] disabled:opacity-30"
                  />
                  <span className="flex min-w-24 flex-1 flex-col sm:flex-row sm:items-baseline sm:gap-2">
                    <span title={r.key} className="truncate font-mono text-[12px]">
                      {r.key}
                    </span>
                    {why && (
                      <span title={`Left unticked: ${why}`} className="truncate text-[11px] text-subtle">
                        differs by design · {why}
                      </span>
                    )}
                  </span>
                  <span className="hidden w-16 text-right font-mono text-[11px] text-muted sm:block">{r.from === null ? "—" : `v${r.from}`}</span>
                  <span className="hidden w-16 text-right font-mono text-[11px] text-muted sm:block">{r.to === null ? "—" : `v${r.to}`}</span>
                  <span className={`w-24 text-right text-[11.5px] whitespace-nowrap sm:w-32 ${s.tone}`}>{label(r.status)}</span>
                </label>
              );
            })}
          </div>
          <div className="mt-3 flex flex-wrap items-center gap-2">
            <button className={primary} disabled={!picked.size || !planned} onClick={() => (setDone(null), setReviewing(true))}>
              Review {picked.size} {picked.size === 1 ? "key" : "keys"}
            </button>
            <span className="text-[11.5px] text-subtle">
              {plan.error
                ? `You can't promote from ${fromName} to ${toName}: ${plan.error}`
                : `Shows what it adds and overwrites in ${toName} before anything is written. Keys that differ by design start unticked.`}
            </span>
          </div>
        </>
      )}

      {cmp.data && reviewing && planned && from && to && (
        <PromoteReview
          from={from}
          to={to}
          fromName={fromName}
          toName={toName}
          path={path}
          rows={reviewRows}
          request={planned.request}
          onBack={() => setReviewing(false)}
          onDone={(d) => {
            setDone(d);
            setReviewing(false);
            if (named) go({ view: "compare", from, to, path: path === "/" ? undefined : path }, true);
            cmp.reload();
            plan.reload();
            reloadEnvs();
          }}
        />
      )}

      {done && (
        <div className="fade-in mt-3 text-[12px] text-muted">
          {done.text} ·{" "}
          <Link className="text-accent hover:underline" href={secretsHref(project.id, { env: to })}>
            open {toName}
          </Link>
          <Warnings items={done.warnings} className="mt-1.5" />
        </div>
      )}
    </div>
  );
}

/** The keys a promote writes, each as added or changed with its fingerprints and a masked value diff, then an explicit confirm naming the target. */
function PromoteReview(p: { from: string; to: string; fromName: string; toName: string; path: string; rows: PromoteRow[]; request: boolean; onBack: () => void; onDone: (d: { text: string; warnings: string[] }) => void }) {
  const { api } = useSecrets();
  const [message, setMessage] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const n = p.rows.length;
  const keys = `${n} ${n === 1 ? "key" : "keys"}`;
  // Each side as stored (references unexpanded), revealed and audited like any reveal.
  const sides = (r: PromoteRow) => async (): Promise<Revealed> => {
    const added = r.what.includes("added");
    const [now, next] = await Promise.all([added ? Promise.resolve(null) : api.value(p.to, r.key, r.path, false), api.value(p.from, r.key, r.path, false)]);
    return { before: { value: now?.value ?? null, link: null, empty: "not set" }, after: { value: next.value, link: null, empty: "" } };
  };
  const promote = async () => {
    setBusy(true);
    setError(null);
    try {
      // Exactly what was reviewed: a source key that moved since is a 409 to review again.
      const expect = Object.fromEntries(p.rows.map((x) => [x.key, x.source_stamp]));
      const r = await api.promote(p.to, p.from, { path: p.path, keys: p.rows.map((x) => x.key), message: message || undefined, expect });
      const text = r.request
        ? `Opened change request ${r.request.id} in ${p.toName} with ${r.request.items.length} ${r.request.items.length === 1 ? "key" : "keys"} (it needs ${r.request.approvals_needed} approval${r.request.approvals_needed === 1 ? "" : "s"})`
        : r.change
          ? `Promoted ${r.items.length} ${r.items.length === 1 ? "key" : "keys"} to ${p.toName} as change #${r.change.seq}`
          : "Nothing to promote: they already match";
      p.onDone({ text, warnings: r.warnings });
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };
  return (
    <section className={`${card} fade-in mt-4 p-3`} aria-label="Review the promote">
      <header className="flex flex-wrap items-center gap-2">
        <button className={ghost} onClick={p.onBack} aria-label="Back to the comparison">
          <ArrowLeft className="size-3.5" /> Back
        </button>
        <h2 className="text-[13px] font-semibold tracking-[-0.01em]">
          Promote {keys} from {p.fromName} into {p.toName}
        </h2>
      </header>
      {n === 0 ? (
        <p className="mt-3 text-[12px] text-subtle">Nothing picked differs: go back and tick the keys to copy.</p>
      ) : (
        <ul className="mt-2.5 divide-y divide-line rounded-lg border border-line-2 bg-panel-2/60 px-2.5">
          {p.rows.map((r) => (
            <li key={`${r.path}:${r.key}`} className="py-1.5">
              <ItemWhat item={r} />
              {r.per_environment && <p className="mt-0.5 text-[11px] text-danger">Probably meant to differ: {r.per_environment}.</p>}
              {(r.from_fp || r.to_fp) && <MaskedCompare load={sides(r)} labels={[r.what.includes("added") ? p.to : `${p.to} now`, `from ${p.from}`]} held={[!r.what.includes("added"), true]} />}
            </li>
          ))}
        </ul>
      )}
      <p className="mt-2.5 flex items-start gap-1.5 text-[12px] text-muted">
        {p.request ? <Lock className="mt-0.5 size-3.5 shrink-0 text-accent" /> : null}
        <span>
          {p.request
            ? `${p.toName} takes changes only through approvals: this opens a change request that ${promoteSummary(p.rows)} once approved.`
            : `This ${promoteSummary(p.rows) || "changes nothing"} in ${p.toName}, as one change you can roll back.`}{" "}
          Keys only in {p.toName} stay as they are.
        </span>
      </p>
      <div className="mt-2.5 flex flex-wrap items-center gap-2">
        <input value={message} onChange={(e) => setMessage(e.target.value)} placeholder={`promoted ${keys} from ${p.from}`} className={`${field} max-w-sm flex-1`} aria-label="Message" />
        <button className={p.request ? button : primary} disabled={!n || busy} onClick={promote}>
          {p.request && <GitPullRequestArrow className="size-3.5" />}
          {busy ? "Promoting…" : p.request ? `Open a change request in ${p.toName}` : `Promote ${keys} into ${p.toName}`}
        </button>
      </div>
      <ErrorNote error={error} className="mt-2" onDismiss={() => setError(null)} />
    </section>
  );
}
