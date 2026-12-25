/**
 * What to do when an agent can't run on a machine yet (`lib/agents-setup.ts`): no provider
 * installed, or none logged in. The machine card, the launcher and a project's actions show it
 * instead of a launch that would fail: sign in (in the card: the provider's own login runs on the
 * machine, `sign-in.tsx`), install one from the ACP registry or use an endpoint (machine settings,
 * opened at that section), or check again after doing it elsewhere.
 */

import { Cable, LogIn, Plus, Sparkles } from "lucide-react";
import { useState } from "react";
import { reachable, type Machine, type ProviderInfo } from "@/lib/agents-api";
import { readiness } from "@/lib/agents-setup";
import { setAgentsView } from "@/lib/agents-surface";
import { accessOffer, ONE_CLICK_LINE, type AccessOffer } from "@/lib/model-access";
import { primary } from "../ui";
import { useCanvasAccess } from "./access";
import { OneClickLine } from "./model-access";
import { SignInPanel, startSignIn, useSignIns } from "./sign-in";
import { useTiled } from "./fleet-context";
import { useAgents } from "./use-agents";

/**
 * Machine settings beside the canvas, scrolled to one of its sections (`Providers`, `Endpoints`);
 * `then` runs on the section once it's there (opening "Add agent").
 */
export function openMachineSettings(machine: string, section?: string, then?: (el: HTMLElement) => void) {
  openSettings(`m:${machine}`, section, then);
}

/** Settings beside the canvas (`owner`, `m:…`, `p:…`), scrolled to one of its sections. */
export function openSettings(target: string, section?: string, then?: (el: HTMLElement) => void) {
  setAgentsView({ kind: "settings", target });
  if (!section || typeof document === "undefined") return;
  let tries = 0;
  const find = () => {
    // The page went away while it looked (a test's document torn down).
    if (typeof document === "undefined") return;
    const el = document.querySelector<HTMLElement>(`[data-panel] section[aria-label="${CSS.escape(section)}"], section[aria-label="${CSS.escape(section)}"]`);
    if (el) {
      const reduce = window.matchMedia?.("(prefers-reduced-motion: reduce)").matches;
      el.scrollIntoView?.({ block: "start", behavior: reduce ? "auto" : "smooth" });
      then?.(el);
    } else if (++tries < 20) setTimeout(find, 50);
  };
  setTimeout(find, 0);
}

/** "Add agent" (the ACP registry) in the machine's Providers section. */
export const openRegistry = (machine: string) =>
  openMachineSettings(machine, "Providers", (el) => [...el.querySelectorAll<HTMLButtonElement>("button")].find((b) => b.textContent?.trim() === "Add agent")?.click());

/**
 * The panel, or nothing when an agent can run there (or it's offline: the card says so). On the
 * canvas, a machine whose providers need a login is offered model access first (docs/code/gateway.md,
 * "One click"): "Set up model access", or "Use <gateway>" when the owner has one, or, for a new
 * sandbox the relay is joining, that it is; signing in on the machine alone is the quiet way. The
 * one click runs without a dialog: its line takes the button's place while it goes.
 */
export function ProviderSetup({ machine, className = "" }: { machine: Machine; className?: string }) {
  const { client, focus, readOnly } = useAgents();
  const tiled = useTiled(`m:${machine.id}`);
  const access = useCanvasAccess();
  const [busy, setBusy] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [alone, setAlone] = useState(false);
  const r = readiness(machine);
  const signIns = useSignIns().filter((s) => s.machine === machine.id);
  if (readOnly || (r.state !== "none" && r.state !== "login")) return null;
  if (r.state === "login" && access?.editable && access.planKnown && !alone && !signIns.length) {
    const machines = [...client.data.machines.values()].map((x) => x.value);
    const offer = accessOffer(machine, access.plan, machines);
    // Among many machines its mark in the header pulses while it joins (`ViaMarks`).
    if (tiled && offer.kind === "joining") return null;
    return (
      <AccessOfferPanel
        machine={machine}
        offer={offer}
        className={className}
        onSetUp={() => access.setUpAccess()}
        going={access.oneClick}
        onUse={() => access.joinGateway(machine.id)}
        onAlone={() => setAlone(true)}
      />
    );
  }
  const run = async (key: string, fn: () => Promise<unknown>) => {
    setBusy(key);
    setError(null);
    try {
      await fn();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(null);
    }
  };
  const login = (p: ProviderInfo) => run(`login:${p.id}`, () => startSignIn(client, machine, p));
  const refresh = () => run("refresh", () => client.run(machine.id, { type: "provider.refresh" }));
  const link = "inline-flex items-center gap-1 text-[11.5px] text-muted underline-offset-2 hover:text-fg hover:underline disabled:opacity-40";
  return (
    <div data-nodrag role="group" aria-label={r.state === "none" ? "Set up a provider" : "Log in to a provider"} className={`space-y-2 rounded-lg border border-accent/35 px-3 py-2.5 ${className}`}>
      {r.state === "none" ? (
        <>
          <p data-line className="text-[12px]">No agent can run on {machine.name} yet: it has no provider.</p>
          <div className="flex flex-wrap gap-1.5">
            <button type="button" onClick={() => openRegistry(machine.id)} className={primary}>
              <Plus className="size-3.5" /> Add from the ACP registry
            </button>
            <button type="button" onClick={() => openMachineSettings(machine.id, "Endpoints")} className="inline-flex h-7 items-center gap-1.5 rounded-md border border-line-2 px-2.5 text-[12px] text-muted transition-colors hover:bg-fg/[0.05] hover:text-fg">
              <Cable className="size-3.5" /> Use an endpoint or gateway
            </button>
          </div>
          <p className="text-[11px] text-subtle">
            Or install Claude Code or Codex on it, then{" "}
            <button type="button" disabled={busy !== null} onClick={refresh} className={link}>
              {busy === "refresh" ? <span className="shimmer">checking…</span> : "check again"}
            </button>
            .
          </p>
        </>
      ) : (
        <>
          <p data-line className="text-[12px]">Sign in to a provider to start working on {machine.name}.</p>
          {signIns.map((s) => (
            <SignInPanel key={s.key} s={s} client={client} focus={focus} />
          ))}
          {r.missing.some((p) => !signIns.some((s) => s.provider.id === p.id)) && (
            <div className="flex flex-wrap gap-1.5">
              {r.missing
                .filter((p) => !signIns.some((s) => s.provider.id === p.id))
                .map((p) => (
                  <button key={p.id} type="button" disabled={busy !== null || !machine.online} onClick={() => login(p)} className={primary}>
                    <LogIn className="size-3.5" /> {busy === `login:${p.id}` ? <span className="shimmer">Starting…</span> : `Sign in to ${p.name}`}
                  </button>
                ))}
            </div>
          )}
          <p className="text-[11px] text-subtle">
            With your own {r.missing.map((p) => p.name).join(" or ")} account, on its own sign-in page. Or{" "}
            <button type="button" onClick={() => openMachineSettings(machine.id, "Endpoints")} className={link}>
              use an endpoint
            </button>
            ,{" "}
            <button type="button" onClick={() => openRegistry(machine.id)} className={link}>
              add another agent
            </button>
            , or{" "}
            <button type="button" disabled={busy !== null} onClick={refresh} className={link}>
              {busy === "refresh" ? <span className="shimmer">check again</span> : "check again"}
            </button>{" "}
            after logging in elsewhere.
          </p>
        </>
      )}
      {error && (
        <p role="alert" className="text-[12px] text-danger">
          {error}
        </p>
      )}
    </div>
  );
}

/**
 * The card's model access offer: one primary button, the notice's line, and signing in here alone.
 * While the one click runs (`going`), its line instead of the button.
 */
function AccessOfferPanel({ machine, offer, className, onSetUp, onUse, onAlone, going }: { machine: Machine; offer: AccessOffer; className: string; onSetUp: () => void; onUse: () => Promise<void>; onAlone: () => void; going: boolean }) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const link = "text-[11.5px] text-muted underline-offset-2 hover:text-fg hover:underline";
  const use = async () => {
    setBusy(true);
    setError(null);
    try {
      await onUse();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };
  return (
    <div data-nodrag role="group" aria-label="Model access" className={`space-y-2 rounded-lg border border-accent/35 px-3 py-2.5 ${className}`}>
      {offer.kind === "joining" ? (
        <p data-line className="text-[12px]">
          <span className="shimmer">Joining your model access…</span>
        </p>
      ) : offer.kind === "setup" && going ? (
        <OneClickLine />
      ) : (
        <>
          <p data-line className="text-[12px]">{offer.kind === "use" ? `Use ${offer.name} to start working on ${machine.name}.` : `Give ${machine.name} and your other machines their models, in one click.`}</p>
          <button type="button" disabled={busy || (offer.kind === "use" && !reachable(machine))} onClick={offer.kind === "use" ? () => void use() : onSetUp} className={primary}>
            <Sparkles className="size-3.5" /> {busy ? <span className="shimmer">Joining…</span> : offer.kind === "use" ? `Use ${offer.host?.name ?? "the gateway"}` : "Set up model access"}
          </button>
          <p className="text-[11px] leading-snug text-subtle">{offer.kind === "use" ? (offer.host ? `Its AI requests go out from ${offer.host.name}.` : null) : ONE_CLICK_LINE}</p>
        </>
      )}
      {!(offer.kind === "setup" && going) && (
        <button type="button" onClick={onAlone} className={link}>
          Sign in on this machine only
        </button>
      )}
      {error && (
        <p role="alert" className="text-[12px] text-danger">
          {error}
        </p>
      )}
    </div>
  );
}
