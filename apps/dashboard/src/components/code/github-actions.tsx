import { useCallback, useEffect, useState } from "react";
import { codeApi, type ActionsOnRoll, type Repo } from "@/lib/code-api";
import { formatBytes } from "@/lib/roll-api";
import { Link } from "@/components/link";
import { Connecting, CopyButton, LoadError, Panel, Switch, useCopy } from "../ui";
import { Problem } from "./connect-host";

/**
 * GitHub Actions on roll's machines (docs/code/ci-actions.md): one switch per connected GitHub
 * organisation, the repositories whose CI page moves their jobs, and what runs now at what price. Only
 * someone who manages the owner sees this, and only where roll has machines for it.
 */

const errText = (e: unknown) => (e instanceof Error ? e.message : String(e));
const REFRESH_MS = 10_000;

const LINE = "runs-on: roll";
/** Repositories named here. */
const SHOWN = 8;
const price = (nanos: number) => `$${(nanos / 1e9).toFixed(4)}`;

/** `onAvailable`: whether there's anything to show here, once it's known (a menu that links to it). */
export function GithubActions({ owner, repos = [], onAvailable }: { owner: string; repos?: Repo[]; onAvailable?: (yes: boolean) => void }) {
  const [state, setState] = useState<ActionsOnRoll | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState<number | null>(null);
  const [version, setVersion] = useState(0);
  const { copied, copy } = useCopy();
  const reload = useCallback(() => setVersion((v) => v + 1), []);

  useEffect(() => {
    let alive = true;
    const read = () =>
      codeApi.ciActions(owner).then(
        (r) => alive && (setState(r), setError(null)),
        (e) => alive && setError(errText(e)),
      );
    void read();
    const t = setInterval(() => document.visibilityState === "visible" && void read(), REFRESH_MS);
    return () => {
      alive = false;
      clearInterval(t);
    };
  }, [owner, version]);

  const available = state?.available;
  useEffect(() => {
    if (available != null) onAvailable?.(available);
  }, [available, onAvailable]);

  const turn = async (installation: number, on: boolean) => {
    setBusy(installation);
    setError(null);
    try {
      setState(await codeApi.setCiActions(owner, on, installation));
    } catch (e) {
      setError(errText(e));
    }
    setBusy(null);
  };

  if (state && !state.available) return null;
  // GitHub runs public repositories' jobs for free.
  const movable = repos.filter((r) => r.source === "github" && r.visibility === "private");
  const on = state?.organisations.some((o) => o.on) ?? false;
  return (
    <section id="github-actions" className="scroll-mt-24">
      <Panel title="GitHub Actions on roll">
        <div className="border-b border-line px-5 py-3 text-[12.5px] leading-relaxed text-muted">
          <p>Pick a repository: roll finds its jobs and opens the pull request that runs them here, on a fresh machine each.</p>
          {movable.length > 0 && (
            <p className="mt-2 flex flex-wrap gap-x-4 gap-y-1">
              {movable.slice(0, SHOWN).map((r) => (
                <Link key={r.id} href={`/${r.full_name}/ci`} className="text-accent hover:underline">
                  {r.name}
                </Link>
              ))}
              {movable.length > SHOWN && <span className="text-subtle">and {(movable.length - SHOWN).toLocaleString("en-US")} more, each on its CI page</span>}
            </p>
          )}
          <p className="mt-3 flex flex-wrap items-center gap-2">
            <span>Or write the line yourself:</span>
            <code className="rounded-md border border-line-2 bg-panel-2 px-2 py-1 font-mono text-[12px] text-fg">{LINE}</code>
            <CopyButton id="runs-on" text={LINE} copied={copied} onCopy={copy} label="Copy the line" />
          </p>
        </div>
        {error && state ? (
          <div className="border-b border-line px-5 py-3">
            <Problem>{error}</Problem>
          </div>
        ) : null}
        {state === null ? (
          error ? (
            <LoadError what="GitHub Actions" error={error} onRetry={reload} />
          ) : (
            <div className="px-5 py-4">
              <Connecting shape="lines" rows={2} label="Reading GitHub Actions…" />
            </div>
          )
        ) : state.organisations.length === 0 ? (
          <p className="px-5 py-4 text-[12px] text-subtle">Connect {owner} to its GitHub organisation above first.</p>
        ) : (
          <ul aria-label="GitHub organisations">
            {state.organisations.map((o) => (
              <li key={o.installation_id} className="flex items-start gap-3 border-b border-line px-5 py-3.5 last:border-0">
                <div className="min-w-0 flex-1">
                  <p className="font-mono text-[13px] font-medium">{o.account}</p>
                  <p className={`mt-0.5 text-[11.5px] break-words ${o.problem ? "text-danger" : "text-subtle"}`}>
                    {o.problem ??
                      (!o.organisation
                        ? "A personal account. GitHub lets only organisations share runners between their repositories."
                        : o.on
                          ? "Jobs that say runs-on: roll run here."
                          : "Off.")}
                  </p>
                </div>
                {o.organisation && (
                  <Switch checked={o.on} disabled={busy !== null} onChange={(v) => void turn(o.installation_id, v)} aria-label={`GitHub Actions of ${o.account} on roll`} />
                )}
              </li>
            ))}
          </ul>
        )}
        {state && on && (
          <div className="border-t border-line px-5 py-3.5">
            {state.refused_because && (
              <div className="mb-3">
                <Problem>Jobs wait: {state.refused_because}.</Problem>
              </div>
            )}
            {!state.refused_because && state.waits_for_room && (
              <p className="mb-3 text-[12px] text-muted">Some jobs wait: roll&rsquo;s machines are all busy. They start in turn, and waiting is free.</p>
            )}
            <table className="w-full text-left text-[12px]">
              <thead className="text-[11px] text-subtle">
                <tr>
                  <th className="pb-1.5 font-normal">runs-on</th>
                  <th className="pb-1.5 font-normal">Machine</th>
                  <th className="pb-1.5 font-normal">A minute</th>
                  <th className="pb-1.5 text-right font-normal">Running now</th>
                </tr>
              </thead>
              <tbody>
                {state.sizes.map((s) => (
                  <tr key={s.label}>
                    <td className="py-1 font-mono">{s.label}</td>
                    <td className="py-1 text-muted">
                      {s.vcpus} vCPU, {s.memory_gb} GB
                      {state.vcpu_limit !== null && s.vcpus > state.vcpu_limit && <span className="text-subtle"> (larger than your plan runs)</span>}
                    </td>
                    <td className="py-1 font-mono text-muted">{price(s.nanos_per_minute)}</td>
                    <td className="py-1 text-right font-mono">
                      {s.running}
                      {s.starting > 0 && <span className="text-subtle"> +{s.starting}</span>}
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
            <p className="mt-3 text-[11.5px] text-subtle">
              Billed by the millisecond a job runs; starting its machine is free. Cache: {formatBytes(state.cache_bytes)} of {state.cache_limit_bytes / 1e9} GB, free.
              {state.vcpu_limit === null ? " No limit on jobs at once." : ` Your plan runs up to ${state.vcpu_limit.toLocaleString("en-US")} vCPUs at once.`}
            </p>
          </div>
        )}
      </Panel>
    </section>
  );
}
