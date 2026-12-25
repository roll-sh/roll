import { HorizonMark } from "@roll/brand";
import { useEffect, useRef, useState, type ReactNode } from "react";
import { accessApi, catalogFor, waitsForAdmin, type Me, expiriesUnder, ipProblems, parseRate, rulesMissing, type Catalog, type Grant, type Policy } from "@/lib/access-api";
import { rulesOfChoice, tabsFor, type Choice } from "@/lib/consent";
import { toDo } from "@/lib/reauth";
import { Collapse } from "../agents/animated-height";
import { Link } from "../link";
import { btn, Connecting, CopyButton, ErrorNote, input, primary, useCopy } from "../ui";
import { Fold, HowMuch, Pick } from "./how-much";
import { ConnectPanel } from "./overview";
import { AccessShell } from "./shell";
import { useShownOnce } from "../resource/here";

/** `/dashboard/access/new`: a name, how much it can do and until when, then the key (its token, `rlt_…`), shown once.
 *  The whole builder and the rarer limits open in place. */
export function NewToken() {
  const [catalog, setCatalog] = useState<Catalog | null>(null);
  // The name takes focus without the page jumping to it.
  const nameField = useRef<HTMLInputElement>(null);
  useEffect(() => {
    if (catalog) nameField.current?.focus({ preventScroll: true });
  }, [catalog]);
  const [me, setMe] = useState<Me | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [name, setName] = useState("");
  const [choice, setChoice] = useState<Choice>({ tab: null, project: null, custom: [] });
  const [exact, setExact] = useState(false);
  const [limits, setLimits] = useState(false);
  // The lifetime picked; one the team's rules don't allow falls to its longest.
  const [expiryMs, setExpiryMs] = useState<number | null>(30 * 86_400_000);
  // The team's rules (the operator's to read): their caps apply here before the API refuses.
  const [policy, setPolicy] = useState<Policy | null>(null);
  useEffect(() => {
    accessApi.policy().then(setPolicy, () => {});
  }, []);
  // A start later on (Cloudflare's TTL start): the expiry counts from it.
  const [starts, setStarts] = useState("");
  const [ips, setIps] = useState("");
  const [rateText, setRateText] = useState("");
  const [askOtherwise, setAskOtherwise] = useState(false);
  const [decoy, setDecoy] = useState(false);
  const [busy, setBusy] = useState(false);
  const [made, setMade] = useShownOnce<{ grant: Grant; token: string }>("the new key");

  useEffect(() => {
    accessApi
      .catalog()
      .then(async (c) => {
        const me = await accessApi.me().catch(() => null);
        setMe(me);
        c = catalogFor(c, me);
        setCatalog(c);
        // The least first.
        setChoice({ tab: c.presets.find((p) => p.id === "read-only") ?? c.presets[0] ?? null, project: null, custom: [] });
      })
      .catch((e) => setError(e instanceof Error ? e.message : String(e)));
  }, []);

  const rules = rulesOfChoice(choice);
  const tabs = tabsFor(null, catalog?.presets ?? []);
  const ipList = ips.split(/[\s,]+/).filter(Boolean);
  const rate = parseRate(rateText);
  const rateCap = policy?.max_rate_per_minute ?? null;
  const expiries = expiriesUnder(policy);
  const picked = expiries.findIndex((x) => x.ms === expiryMs);
  const expiry = picked >= 0 ? picked : expiries.length - 1;
  const startMs = starts ? new Date(starts).getTime() : null;
  const missing = rulesMissing(rules, choice.tab?.id ?? choice.from, catalog?.presets ?? []);
  // As the page goes, top to bottom: the first is what's said beside the button.
  const problems = [
    ...(name.trim() ? [] : ["Name the key"]),
    ...(missing ? [missing] : []),
    ...ipProblems(ipList),
    ...(rate.problem ? [rate.problem] : []),
    ...(rateCap !== null && rate.rate !== null && rate.rate > rateCap ? [`Your team's rules allow at most ${rateCap} requests a minute`] : []),
    ...(startMs !== null && !(startMs > Date.now()) ? ["The start has to be later than now"] : []),
  ];

  const create = async () => {
    setBusy(true);
    setError(null);
    try {
      const ms = expiries[expiry].ms;
      const made = await toDo(`Make the key ${name.trim()}`, () => accessApi.create({ name: name.trim(), rules, not_before: startMs, expires_at: ms === null ? null : (startMs ?? Date.now()) + ms, ip_allow: ipList, rate_per_minute: rate.rate ?? rateCap, ask_otherwise: askOtherwise, decoy }));
      setMade(made, { name: `The key ${made.grant.name}`, end: () => accessApi.revoke(made.grant.id) });
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  if (made) return <Made made={made} />;
  const extras = [starts && "starts later", ipList.length && "some networks only", rate.rate && `${rate.rate} a minute`, askOtherwise && "asks for the rest", decoy && "a decoy"].filter(Boolean);
  return (
    <AccessShell tab="new">
      {!catalog ? (
        error ? <ErrorNote error={error} /> : <Connecting />
      ) : (
        <div className={`mx-auto transition-[max-width] duration-200 ease-out motion-reduce:transition-none ${exact ? "max-w-[54rem]" : "max-w-[32rem]"}`}>
          <h1 className="text-2xl font-semibold tracking-[-0.04em]">New key</h1>
          <p className="mt-1 text-[13px] text-muted">For the API, the CLI and MCP. It can do exactly what you pick here.</p>
          {/* The rules builder has forms of its own, so this one's fields name it (`form`) and nothing is inside it. */}
          <form
            id="new-token"
            onSubmit={(e) => {
              e.preventDefault();
              if (!busy && problems.length === 0) void create();
            }}
          />
          <div className="mt-5 rounded-xl border border-line bg-panel p-5">
            <input
              ref={nameField}
              form="new-token"
              aria-label="Name"
              value={name}
              onChange={(e) => setName(e.target.value)}
              placeholder="Name it, like ci or my laptop"
              maxLength={64}
              className={`${input} mb-3 h-10 w-full text-[14px]`}
            />
            <HowMuch
              label="What it can do"
              tabs={tabs}
              catalog={catalog}
              value={choice}
              onChange={setChoice}
              exact={exact}
              onExact={setExact}
              askOtherwise={askOtherwise}
              when={
                <Pick label="When it ends" value={String(expiry)} onChange={(v) => setExpiryMs(expiries[Number(v)].ms)}>
                  {expiries.map((x, i) => (
                    <option key={x.label} value={i}>
                      {x.ms === null ? "Until I remove it" : `For ${x.label}`}
                    </option>
                  ))}
                </Pick>
              }
            />
            <Fold open={limits} onToggle={() => setLimits(!limits)}>
              More limits{!limits && extras.length > 0 && <span className="text-accent">{extras.join(", ")}</span>}
            </Fold>
            <Collapse open={limits}>
              <div className="grid gap-x-4 gap-y-3.5 pt-3 sm:grid-cols-2">
                <Field label="Only from these networks">
                  <input form="new-token" value={ips} onChange={(e) => setIps(e.target.value)} placeholder="10.0.0.0/8, 203.0.113.4" className={`${input} w-full font-mono text-[12px]`} />
                </Field>
                <Field label={rateCap !== null ? `Requests a minute (at most ${rateCap}: your team's rules)` : "Requests a minute"}>
                  <input form="new-token" value={rateText} onChange={(e) => setRateText(e.target.value)} inputMode="numeric" placeholder={rateCap !== null ? String(rateCap) : "No limit"} className={`${input} w-full font-mono text-[12px]`} />
                </Field>
                <Field label="Works only from">
                  <input form="new-token" type="datetime-local" value={starts} onChange={(e) => setStarts(e.target.value)} className={`${input} w-full font-mono text-[12px]`} />
                </Field>
                <div className="space-y-3 sm:col-span-2">
                  <Check on={askOtherwise} onChange={setAskOtherwise} title="Ask me for anything else">
                    What it isn&apos;t allowed waits for your yes instead of being refused.
                  </Check>
                  <Check on={decoy} onChange={setDecoy} title="Make it a decoy">
                    It never works. Leave it where only an intruder would look, and any use of it tells you and your admins where it came from.
                  </Check>
                </div>
              </div>
            </Collapse>
            <div className="mt-4 border-t border-line pt-4">
              {rules.some((r) => r.actions.reveal === "allow") && <p className="mb-3 text-[12.5px] leading-relaxed text-danger">It can open what&apos;s stored and read passwords and secrets without asking you.</p>}
              {waitsForAdmin(me, rules, askOtherwise) && <p className="mb-3 text-[12.5px] leading-relaxed text-accent">An admin has to approve this first. It works once they do (we&apos;ll email them).</p>}
              <ErrorNote error={error} />
              <div className="flex items-center justify-end gap-2.5">
                {problems.length > 0 && <span className="mr-auto min-w-0 text-[12px] text-subtle">{problems[0]}</span>}
                <Link href="/dashboard/access" className={`${btn} max-sm:min-h-10`}>
                  Cancel
                </Link>
                <button type="submit" form="new-token" disabled={busy || problems.length > 0} className={`${primary} max-sm:min-h-10`}>
                  {busy ? <span className="shimmer">Making it…</span> : "Make the key"}
                </button>
              </div>
            </div>
          </div>
        </div>
      )}
    </AccessShell>
  );
}

function Field({ label, children }: { label: string; children: ReactNode }) {
  return (
    <label className="block space-y-1.5">
      <span className="block text-[12px] text-subtle">{label}</span>
      {children}
    </label>
  );
}

function Check({ on, onChange, title, children }: { on: boolean; onChange: (on: boolean) => void; title: string; children: ReactNode }) {
  return (
    <label className="flex items-start gap-2 text-[13px]">
      <input type="checkbox" checked={on} onChange={(e) => onChange(e.target.checked)} className="mt-0.5" />
      <span>
        {title}
        <span className="block text-[12px] leading-snug text-muted">{children}</span>
      </span>
    </label>
  );
}

function Made({ made }: { made: { grant: Grant; token: string } }) {
  const { copied, copy } = useCopy();
  return (
    <AccessShell tab="new">
      <div className="space-y-6">
        <section className="rise flex items-start gap-4 rounded-xl border border-line bg-panel p-5">
          <HorizonMark state={made.grant.pending ? "idle" : "success"} size={28} />
          <div className="min-w-0 flex-1 space-y-3">
            <div>
              {/* What it is now: a decoy never works, and a person's token can wait for an admin first. */}
              <h1 className="text-[15px] font-medium">
                {made.grant.decoy ? `${made.grant.name} is a decoy` : made.grant.pending ? `${made.grant.name} waits for an admin` : `${made.grant.name} is ready`}
              </h1>
              <p className="mt-1 text-[13px] text-muted">
                {made.grant.decoy
                  ? "It never works: any use of it tells you and roll's admins. Put it where a leak would be found. "
                  : made.grant.pending
                    ? "It works once an admin approves it (they're asked now). "
                    : ""}
                Copy it now: it isn&apos;t shown again. roll keeps only its hash.
              </p>
            </div>
            <div className="flex items-center gap-1 rounded-lg border border-line-2 bg-raised px-3 py-2">
              <code className="min-w-0 flex-1 break-all font-mono text-[12px]">{made.token}</code>
              <CopyButton id="token" text={made.token} copied={copied} onCopy={copy} />
            </div>
            <p className="text-[12px] text-subtle">
              Use it as <code className="font-mono">ROLL_TOKEN</code> for the CLI, or <code className="font-mono">Authorization: Bearer</code> for
              the API and MCP.
            </p>
          </div>
        </section>
        <ConnectPanel token={made.token} />
        <Link href="/dashboard/access" className={btn}>
          Done
        </Link>
      </div>
    </AccessShell>
  );
}
