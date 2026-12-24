import { LoaderCircle } from "lucide-react";
import { useState, type ReactNode } from "react";
import { EXPIRIES, lifetimeCap, parseRate, presetFor, waitsForAdmin, type Allowed, type Catalog, type Me } from "@/lib/access-api";
import { tabsFor } from "@/lib/consent";
import { input } from "../ui";
import { cardButton, CardError, cardPrimary, Head, Problem, type HeadProps } from "./consent-frame";
import { HowMuch, Pick, rulesOfChoice, type Choice } from "./how-much";

/**
 * What a person allows a client, the same on the consent screen and for a device: how much (tabs,
 * starting from what its `scope` asks for), where and until when, said in plain words, with the
 * buttons in view. "Choose exactly" opens the whole builder, the connection's name and its limits.
 * `onAllow` throws to show an error.
 */
export function AllowForm({
  me,
  catalog,
  clientName,
  scope,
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
  head: Omit<HeadProps, "step" | "wide">;
  /** Above the choices: the app's own words, a device's code. */
  intro?: ReactNode;
  /** Right above the buttons: whose app this is. */
  notice?: ReactNode;
  foot?: ReactNode;
  onAllow: (a: Allowed) => Promise<void>;
  onDeny: () => void | Promise<void>;
}) {
  const tabs = tabsFor(scope, catalog.presets);
  const [choice, setChoice] = useState<Choice>(() => {
    const asked = presetFor(scope ?? undefined, catalog.presets);
    return { tab: tabs.find((t) => t.id === asked?.id) ?? tabs.find((t) => t.id === "agent") ?? tabs[0] ?? null, project: "", custom: [] };
  });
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
  const oneProject = !choice.project && choice.tab !== null && (scope ?? "").split(/\s+/).includes("project");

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
      {oneProject && <p className="mt-2 text-[12px] text-muted">{clientName} only asked for one project. Pick which one above.</p>}

      {/* With the builder open the page is long: the answer stays at hand. */}
      <div className={exact ? "sticky bottom-0 -mx-5 -mb-5 mt-4 rounded-b-2xl border-t border-line bg-panel px-5 pt-4 pb-5" : "mt-4 border-t border-line pt-4"}>
        <div className="space-y-2 text-[12.5px] leading-relaxed text-muted">
          {notice}
          {cap && (EXPIRIES[expiry].ms ?? Infinity) > cap.days * 86_400_000 && (
            <p>
              This connection ends in {cap.days} {cap.days === 1 ? "day" : "days"}: {cap.product.endsWith("s") ? `roll ${cap.product}' policy` : `roll ${cap.product}'s policy`}.
            </p>
          )}
          {rules.some((r) => r.actions.reveal === "allow") && (
            <p className="text-danger">{clientName} can read passwords and secrets without asking you. Allow it only if you started this yourself.</p>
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
        {foot}
      </div>
    </div>
  );
}
