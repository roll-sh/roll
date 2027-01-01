import { useState } from "react";
import { orgsApi, type NameProof as Proof } from "@/lib/orgs-api";
import { btn, CopyButton, ErrorNote, useCopy } from "../ui";

/**
 * A well-known name is kept for whoever owns its domain (docs/orgs.md, "Names"): the record that
 * shows it's theirs, asked for with a press, and looked for with another.
 */
export function NameProof({ name, domain, onProved }: { name: string; domain: string; onProved: () => void }) {
  const [proof, setProof] = useState<Proof | null>(null);
  const [missed, setMissed] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const { copied, copy } = useCopy();

  const ask = async () => {
    setBusy(true);
    setError(null);
    try {
      const p = await orgsApi.proveName(name);
      if (p.proved) return onProved();
      setMissed(proof !== null);
      setProof(p);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="rise w-full rounded-lg border border-line bg-panel p-3">
      <div className="flex items-center justify-between gap-3">
        <p className="min-w-0 text-[12.5px] leading-relaxed">
          <span className="font-medium">{name}</span> <span className="text-muted">is kept for whoever owns {domain}.</span>
        </p>
        {!proof && (
          <button type="button" className={`${btn} shrink-0`} disabled={busy} onClick={() => void ask()}>
            It&apos;s ours
          </button>
        )}
      </div>
      {proof && (
        <div className="rise mt-2">
          <p className="text-[12.5px] leading-relaxed text-muted">Add this record where {domain}&apos;s DNS is kept, then check.</p>
          <dl className="mt-2 divide-y divide-line border-y border-line">
            {(
              [
                ["Type", "TXT"],
                ["Name", proof.dns.name],
                ["Value", proof.dns.value],
              ] as const
            ).map(([k, v]) => (
              <div key={k} className="flex h-9 items-center gap-3">
                <dt className="w-10 shrink-0 text-[12px] text-subtle">{k}</dt>
                <dd className="flex min-w-0 flex-1 items-center gap-1">
                  <code title={v} className="min-w-0 flex-1 truncate font-mono text-[12px]">
                    {v}
                  </code>
                  {k !== "Type" && <CopyButton id={k} text={v} copied={copied} onCopy={copy} label={`Copy ${k.toLowerCase()}`} />}
                </dd>
              </div>
            ))}
          </dl>
          <div className="mt-3 flex items-center justify-between gap-3">
            <p role="status" className="min-w-0 text-[12px] leading-relaxed text-subtle">
              {missed ? "It isn't there yet. A new record can take a few minutes." : ""}
            </p>
            <button type="button" className={`${btn} shrink-0`} disabled={busy} onClick={() => void ask()}>
              {busy ? <span className="shimmer">Checking…</span> : "Check"}
            </button>
          </div>
        </div>
      )}
      <ErrorNote error={error} />
    </div>
  );
}
