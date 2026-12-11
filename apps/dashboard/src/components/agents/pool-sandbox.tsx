/**
 * "+ Add → CLIProxyAPI on a sandbox" (docs/code/agents.md, "On the canvas"): a pool is an org's,
 * so for an org it rents the smallest sandbox and makes the pool on it (`lib/pool-host.ts`, each step
 * said as it happens), then opens the pool's sign-ins; a person's own owner is told that and pointed
 * at making an org.
 */

import { useEffect, useRef, useState } from "react";
import type { RentStep } from "@/lib/pool-host";
import type { Sandbox } from "@/lib/sandboxes-api";
import { POOL_TERMS, RentProgress } from "../bots/pool-rent";
import { primaryBtn } from "./gateway/shared";
import { Dialog } from "./ui/dialog";
import { useAgents } from "./use-agents";

/** The org's pool in its bots settings, where members add their accounts. */
export const poolSettingsHref = (owner: string) => `/dashboard/bots/settings?owner=${encodeURIComponent(owner)}&tab=pool`;

const message = (e: unknown) => (e instanceof Error ? e.message : String(e));

export function PoolOnSandbox({ open, onClose, onExited }: { open: boolean; onClose: () => void; onExited: () => void }) {
  const { services, owner } = useAgents();
  const pool = services?.pool;
  const [kind, setKind] = useState<"org" | "person" | "unknown" | null>(null);
  const [step, setStep] = useState<RentStep["step"] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const alive = useRef(true);
  useEffect(() => {
    alive.current = true;
    if (!pool?.ownerKind) setKind("unknown");
    else
      pool.ownerKind(owner).then(
        (k) => alive.current && setKind(k),
        () => alive.current && setKind("unknown"),
      );
    return () => {
      alive.current = false;
    };
  }, [pool, owner]);
  const busy = step !== null && step !== "done" && !error;
  // The sandbox an earlier try rented: Try again makes the pool on it, never renting a second.
  const rented = useRef<Sandbox | undefined>(undefined);
  const make = async () => {
    if (!pool?.onNewSandbox) return;
    setError(null);
    setStep("renting");
    try {
      await pool.onNewSandbox(
        owner,
        (s) => {
          if (s.step === "starting" || s.step === "making") rented.current = s.sandbox;
          if (alive.current) setStep(s.step);
        },
        () => !alive.current,
        rented.current,
      );
      if (alive.current) window.location.assign(poolSettingsHref(owner));
    } catch (e) {
      if (alive.current) setError(message(e));
    }
  };
  const person = kind === "person";
  return (
    <Dialog
      open={open}
      onClose={onClose}
      onExited={onExited}
      busy={busy}
      title={person ? "A pool is an org's" : "CLIProxyAPI on a sandbox"}
      lead={person ? undefined : `A pool for ${owner}: members sign their own Claude and ChatGPT accounts in to it, and the org's bots and machines run on them.`}
      footer={
        person ? (
          <a href="/dashboard/orgs/new" className={primaryBtn}>
            Make an organisation
          </a>
        ) : (
          <>
            <button type="button" onClick={onClose} disabled={busy} className="h-8 rounded-lg px-3 text-[12.5px] text-muted hover:text-fg disabled:opacity-50">
              Cancel
            </button>
            <button type="button" onClick={() => void make()} disabled={busy || kind !== "org" || step === "done"} className={primaryBtn}>
              {busy ? <span className="shimmer">Renting…</span> : error ? "Try again" : "Rent and make the pool"}
            </button>
          </>
        )
      }
    >
      {person ? (
        <p className="text-[13px] leading-relaxed text-muted">
          {owner} is your own account: its bots and machines run on your own plan. A pool shares an org&apos;s members&apos; Claude and ChatGPT subscriptions with its bots and machines, so it&apos;s made in an organisation.
        </p>
      ) : (
        <div className="space-y-3 text-[12.5px] leading-relaxed text-muted">
          <ul className="list-disc space-y-1 pl-4">
            <li>roll rents the smallest sandbox for it, paid by {owner}, with nothing else on it. It sleeps when nothing uses it, and wakes for the next request.</li>
            <li>The sign-ins stay on that sandbox: roll never sees them.</li>
            <li>Then connect machines to the pool here once an admin lets machines use it, in its settings.</li>
          </ul>
          {kind === "unknown" && <p className="text-subtle">Couldn&apos;t tell whether {owner} is an organisation. Make the pool from Settings → Bots → Pool instead.</p>}
          {step && <RentProgress at={step} failed={!!error} />}
          {error && (
            <p role="alert" className="text-[12px] text-danger">
              {error}
            </p>
          )}
          <p className="text-[11.5px] text-subtle">{POOL_TERMS}</p>
        </div>
      )}
    </Dialog>
  );
}
