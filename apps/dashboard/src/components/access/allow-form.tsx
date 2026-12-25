import { LoaderCircle } from "lucide-react";
import { useState, type ReactNode } from "react";
import { EXPIRIES, lifetimeCap, parseRate, waitsForAdmin, type Allowed, type Catalog, type Me } from "@/lib/access-api";
import { deploysUnasked, rulesOfChoice, startOf, tabsFor, wantsProject, type Choice } from "@/lib/consent";
import { input } from "../ui";
import { cardButton, CardError, cardPrimary, Head, Problem, type HeadProps } from "./consent-frame";
import { HowMuch, Pick } from "./how-much";

/**
 * What a person allows a client, the same on the consent screen and for a device: how much (tabs,
 * starting from full access where the answer stays on this computer, `here`; `startOf` has the rule),
 * where and until when, said in plain words, with the buttons in view. "Choose exactly" opens the
 * whole builder, the connection's name and its limits.
 * `onAllow` throws to show an error. `cli`: it's roll's own CLI, which asks first in its own way.
 */
export function AllowForm({
  me,
  catalog,
  clientName,
  scope,
  here = false,
  cli = false,
  head,
  intro,
  notice,
  foot,
  onAllow,
  onDeny,
}: {
  me: Me;
  catalog: Catalog;
  clientName: string;
  scope?: string | null;
  /** The answer goes back to this very computer, never to a site or to whoever sent a code. */
  here?: boolean;
  cli?: boolean;
  head: Omit<HeadProps, "step" | "wide">;
  /** Above the choices: the app's own words, a device's code. */
  intro?: ReactNode;
  /** Right above the buttons: whose app this is. */
  notice?: ReactNode;
  foot?: ReactNode;
  onAllow: (a: Allowed) => Promise<void>;
  onDeny: () => void | Promise<void>;
}) {
  const tabs = tabsFor(scope, catalog.presets, cli);
  const [choice, setChoice] = useState<Choice>(() => ({
    tab: startOf(scope, catalog.presets, { here, cli }, (rules) => waitsForAdmin(me, rules, false)),
    project: null,
    // Only one that names a project and nothing wider asked for one.
    one: (scope ?? "").split(/\s+/).filter((s) => catalog.presets.some((p) => p.id === s)).join() === "project",
    custom: [],
  }));
  const [exact, setExact] = useState(false);
  const [name, setName] = useState(clientName);
  const [expiry, setExpiry] = useState(2);
  const [rateText, setRateText] = useState("");
  const [askOtherwise, setAskOtherwise] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const rules = rulesOfChoice(choice);
  const rate = parseRate(rateText);
  const cap = lifetimeCap(catalog, rules);
  // What the picked preset's own words already say, once.
  const said = !exact && (choice.tab?.id === "full" || Boolean(cli && choice.tab?.cli_only));
  if (me.kind !== "operator" && me.kind !== "user") return <Problem text="Connect apps signed in to your account, not with a token." next="" />;

  const run = async (f: () => void | Promise<void>) => {
    setBusy(true);
    setError(null);
    try {
      await f();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
      setBusy(false);
    }
  };
  const allow = () =>
    run(() => {
      const ms = EXPIRIES[expiry].ms;
      return onAllow({ name: name.trim() || clientName, rules, expires_at: ms === null ? null : Date.now() + ms, rate_per_minute: rate.rate, ask_otherwise: askOtherwise });
    });

  return (
    <div>
      <Head {...head} step={busy ? "busy" : error ? "problem" : "start"} wide={exact} />
      {intro}
      <HowMuch
        label={`What ${clientName} can do`}
        tabs={tabs}
        catalog={catalog}
        value={choice}
        onChange={setChoice}
        exact={exact}
        onExact={setExact}
        askOtherwise={askOtherwise}
        when={
          <Pick label="When it ends" value={String(expiry)} onChange={(v) => setExpiry(Number(v))}>
            {EXPIRIES.map((x, i) => (
              <option key={x.label} value={i}>
                {x.ms === null ? "Until I remove it" : `For ${x.label}`}
              </option>
            ))}
          </Pick>
        }
        more={
          <div className="grid gap-4 border-t border-line pt-4 sm:grid-cols-2">
            <label className="block space-y-1.5">
              <span className="block text-[12px] text-subtle">Name the connection</span>
              <input value={name} onChange={(e) => setName(e.target.value)} maxLength={64} className={`${input} w-full`} />
            </label>
            <label className="block space-y-1.5">
              <span className="block text-[12px] text-subtle">Requests a minute (optional)</span>
              <input value={rateText} onChange={(e) => setRateText(e.target.value)} inputMode="numeric" placeholder="No limit" className={`${input} w-full font-mono text-[12px]`} />
              {rate.problem && <span className="block text-[11px] text-danger">{rate.problem}</span>}
            </label>
            <label className="flex items-start gap-2 text-[13px] sm:col-span-2">
              <input type="checkbox" checked={askOtherwise} onChange={(e) => setAskOtherwise(e.target.checked)} className="mt-0.5" />
              <span>
                Ask me for anything else
                <span className="block text-[12px] text-muted">What these rules don&apos;t allow waits for your approval instead of being refused.</span>
              </span>
            </label>
          </div>
        }
      />
      {choice.one && choice.tab && !choice.project ? (
        <p className="mt-2 text-[12px] text-muted">{clientName} only asked for one project. Pick which one above.</p>
      ) : (
        wantsProject(choice) && !exact && <p className="mt-2 text-[12px] text-muted">Pick the project it works in above.</p>
      )}

      {/* The answer stays in view, with what it's a yes to, while the choices scroll above it. Not on a screen too short for both. */}
      <div className="z-10 -mx-1 mt-4 -mb-3 border-t border-line bg-panel px-1 pt-4 pb-3 [@media(min-height:34rem)]:sticky [@media(min-height:34rem)]:bottom-0">
        <div className="space-y-2 text-[12.5px] leading-relaxed text-muted">
          {notice}
          {cap && (EXPIRIES[expiry].ms ?? Infinity) > cap.days * 86_400_000 && (
            <p>
              This connection ends in {cap.days} {cap.days === 1 ? "day" : "days"}: {cap.product.endsWith("s") ? `roll ${cap.product}' policy` : `roll ${cap.product}'s policy`}.
            </p>
          )}
          {/* Full access has both among its lines above. */}
          {!said && deploysUnasked(rules) && <p className="text-fg">{clientName} can deploy to production without asking you.</p>}
          {!said && rules.some((r) => r.actions.reveal === "allow") && (
            <p className="text-danger">{clientName} can open what&apos;s stored and read passwords and secrets without asking you. Allow it only if you started this yourself.</p>
          )}
          {waitsForAdmin(me, rules, askOtherwise) && (
            <p className="text-accent">An admin has to approve this first. {clientName} connects now and works once they do (we&apos;ll email them).</p>
          )}
        </div>
        <CardError error={error} />
        <div className="mt-4 grid grid-cols-[1fr_1.7fr] gap-2.5">
          <button onClick={() => run(onDeny)} disabled={busy} className={cardButton}>
            Deny
          </button>
          <button onClick={allow} disabled={busy || rules.length === 0 || Boolean(rate.problem)} className={cardPrimary}>
            {busy && <LoaderCircle className="size-4 shrink-0 animate-spin motion-reduce:animate-none" />}
            <span className="truncate">{busy ? "Connecting…" : `Allow ${clientName}`}</span>
          </button>
        </div>
      </div>
      {foot}
    </div>
  );
}
