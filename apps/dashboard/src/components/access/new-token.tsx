import { HorizonMark } from "@roll/brand";
import { useEffect, useRef, useState } from "react";
import { accessApi, catalogFor, waitsForAdmin, type Me, expiriesUnder, ipProblems, parseRate, presetRules, type Catalog, type Grant, type Policy, type Rule } from "@/lib/access-api";
import { Link } from "../link";
import { btn, Connecting, CopyButton, ErrorNote, input, Panel, primary, useCopy } from "../ui";
import { Builder } from "./builder";
import { ConnectPanel } from "./overview";
import { AccessShell } from "./shell";

/** `/dashboard/access/new`: the permission builder, then the token, shown once. */
export function NewToken() {
  const [catalog, setCatalog] = useState<Catalog | null>(null);
  // The name takes focus without the page jumping to it: the heading and "What it may do" stay in
  // view (an `autoFocus` here opened the page scrolled halfway down).
  const nameField = useRef<HTMLInputElement>(null);
  useEffect(() => {
    if (catalog) nameField.current?.focus({ preventScroll: true });
  }, [catalog]);
  const [me, setMe] = useState<Me | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [name, setName] = useState("");
  const [rules, setRules] = useState<Rule[]>([]);
  // The lifetime picked; one the token policy doesn't allow falls to its longest.
  const [expiryMs, setExpiryMs] = useState<number | null>(30 * 86_400_000);
  // The token policy (the operator's to read): its caps apply here before the API refuses.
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
  const [made, setMade] = useState<{ grant: Grant; token: string } | null>(null);

  useEffect(() => {
    accessApi
      .catalog()
      .then(async (c) => {
        const me = await accessApi.me().catch(() => null);
        setMe(me);
        c = catalogFor(c, me);
        setCatalog(c);
        const start = c.presets.find((p) => p.id === "read-only") ?? c.presets[0];
        if (start) setRules(presetRules(start));
      })
      .catch((e) => setError(e instanceof Error ? e.message : String(e)));
  }, []);

  const ipList = ips.split(/[\s,]+/).filter(Boolean);
  const rate = parseRate(rateText);
  const rateCap = policy?.max_rate_per_minute ?? null;
  const expiries = expiriesUnder(policy);
  const picked = expiries.findIndex((x) => x.ms === expiryMs);
  const expiry = picked >= 0 ? picked : expiries.length - 1;
  const startMs = starts ? new Date(starts).getTime() : null;
  const problems = [
    ...(startMs !== null && !(startMs > Date.now()) ? ["The start has to be later than now"] : []),
    ...(name.trim() ? [] : ["Name the token"]),
    ...(rules.length ? [] : ["Allow at least one action"]),
    ...ipProblems(ipList),
    ...(rate.problem ? [rate.problem] : []),
    ...(rateCap !== null && rate.rate !== null && rate.rate > rateCap ? [`The token policy allows at most ${rateCap} requests a minute`] : []),
  ];

  const create = async () => {
    setBusy(true);
    setError(null);
    try {
      const ms = expiries[expiry].ms;
      setMade(await accessApi.create({ name: name.trim(), rules, not_before: startMs, expires_at: ms === null ? null : (startMs ?? Date.now()) + ms, ip_allow: ipList, rate_per_minute: rate.rate ?? rateCap, ask_otherwise: askOtherwise, decoy }));
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  if (made) return <Made made={made} />;
  return (
    <AccessShell tab="new">
      <div className="space-y-6">
        <div>
          <h1 className="text-2xl font-semibold tracking-[-0.04em]">New token</h1>
          <p className="mt-1 max-w-2xl text-[13px] text-muted">
            A token can do exactly what you choose here, on the API, from the CLI and over MCP. Give it the least it needs: you can
            always make another.
          </p>
        </div>
        {!catalog ? (
          error ? <ErrorNote error={error} /> : <Connecting />
        ) : (
          <>
            <Panel title="What it may do">
              <div className="p-5">
                <Builder catalog={catalog} rules={rules} onChange={(r) => setRules(r)} askOtherwise={askOtherwise} />
                <label className="mt-4 flex items-start gap-2 text-[13px]">
                  <input type="checkbox" checked={askOtherwise} onChange={(e) => setAskOtherwise(e.target.checked)} className="mt-0.5" />
                  <span>
                    Ask me for anything else
                    <span className="block text-[12px] text-muted">
                      What these rules don't allow waits for your approval instead of being refused. Approve once, for a while, or always,
                      and the token grows as you go.
                    </span>
                  </span>
                </label>
                <label className="mt-3 flex items-start gap-2 text-[13px]">
                  <input type="checkbox" checked={decoy} onChange={(e) => setDecoy(e.target.checked)} className="mt-0.5" />
                  <span>
                    A decoy
                    <span className="block text-[12px] text-muted">
                      It never works. Plant it where only an intruder would look (an old repo, a wiki page, a config): any use tells you and
                      your admins where it came from, and the caller is told it isn&apos;t a valid token.
                    </span>
                  </span>
                </label>
              </div>
            </Panel>
            {/* Enter in a field creates the token, as the button does (it's disabled while something's wrong).
                The rules builder stays outside: its buttons aren't the form's. */}
            <form
              className="space-y-6"
              onSubmit={(e) => {
                e.preventDefault();
                if (!busy && problems.length === 0) void create();
              }}
            >
              <Panel title="Name, lifetime and network">
                <div className="grid gap-4 p-5 sm:grid-cols-2 lg:grid-cols-4">
                  <label className="block space-y-1.5">
                    <span className="block text-[12px] text-subtle">Name</span>
                    <input ref={nameField} value={name} onChange={(e) => setName(e.target.value)} placeholder="ci, cursor on my laptop" maxLength={64} className={`${input} w-full`} />
                  </label>
                  <label className="block space-y-1.5">
                    <span className="block text-[12px] text-subtle">Expires after</span>
                    <select value={expiry} onChange={(e) => setExpiryMs(expiries[Number(e.target.value)].ms)} className={`${input} w-full`}>
                      {expiries.map((x, i) => (
                        <option key={x.label} value={i}>
                          {x.label}
                        </option>
                      ))}
                    </select>
                  </label>
                  <label className="block space-y-1.5">
                    <span className="block text-[12px] text-subtle">Starts (optional: it works only from then on)</span>
                    <input type="datetime-local" value={starts} onChange={(e) => setStarts(e.target.value)} className={`${input} w-full font-mono text-[12px]`} />
                  </label>
                  <label className="block space-y-1.5">
                    <span className="block text-[12px] text-subtle">Only from (optional)</span>
                    <input value={ips} onChange={(e) => setIps(e.target.value)} placeholder="10.0.0.0/8, 203.0.113.4" className={`${input} w-full font-mono text-[12px]`} />
                  </label>
                  <label className="block space-y-1.5">
                    <span className="block text-[12px] text-subtle">{rateCap !== null ? `Requests a minute (at most ${rateCap}: the token policy)` : "Requests a minute (optional)"}</span>
                    <input value={rateText} onChange={(e) => setRateText(e.target.value)} inputMode="numeric" placeholder={rateCap !== null ? String(rateCap) : "No limit"} className={`${input} w-full font-mono text-[12px]`} />
                  </label>
                </div>
              </Panel>
              <ErrorNote error={error} />
              <div className="flex items-center gap-3">
                <button type="submit" disabled={busy || problems.length > 0} className={primary}>
                  {busy ? <span className="shimmer">Creating…</span> : "Create token"}
                </button>
                <Link href="/dashboard/access" className={btn}>
                  Cancel
                </Link>
                {problems.length > 0 && <span className="text-[12px] text-subtle">{problems[0]}</span>}
                {problems.length === 0 && waitsForAdmin(me, rules, askOtherwise) && (
                  <span className="text-[12px] text-accent">It reaches what an admin approves first: it works once one does (they're mailed).</span>
                )}
              </div>
            </form>
          </>
        )}
      </div>
    </AccessShell>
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
            <div className="flex items-center gap-1 rounded-lg border border-line bg-bg px-3 py-2">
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
