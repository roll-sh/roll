import { useEffect, useState } from "react";
import { accessApi, expiriesUnder, ipProblems, parseRate, type Grant, type Policy } from "@/lib/access-api";
import { btn, ErrorNote, input, Panel, primary } from "../ui";

/** An expiry that's a date, as people read it. */
const when = (ms: number) => new Date(ms).toLocaleDateString(undefined, { year: "numeric", month: "short", day: "numeric" });

/**
 * A token's limits, changed where the checkup sends you ("Give it an expiry", "Limit addresses",
 * "Limit its rate"; Cloudflare's token edit): when it ends, the addresses it's used from, and its
 * requests a minute, within the token policy. Only what moved is sent; the secret stays.
 */
export function TokenLimits({ g, refresh }: { g: Grant; refresh: () => void }) {
  const [policy, setPolicy] = useState<Policy | null>(null);
  useEffect(() => {
    accessApi.policy().then(setPolicy, () => {});
  }, []);
  const expiries = expiriesUnder(policy);
  // "" keeps its end as it is; otherwise an offer's index (from now).
  const [expiry, setExpiry] = useState("");
  const [ips, setIps] = useState((g.ip_allow ?? []).join(", "));
  const [rateText, setRateText] = useState(g.rate_per_minute ? String(g.rate_per_minute) : "");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [saved, setSaved] = useState(false);

  const ipList = ips.split(/[\s,]+/).filter(Boolean);
  const rate = parseRate(rateText);
  const rateCap = policy?.max_rate_per_minute ?? null;
  const ipsMoved = ipList.join(",") !== (g.ip_allow ?? []).join(",");
  const rateMoved = (rate.rate ?? null) !== (g.rate_per_minute ?? null);
  const picked = expiry === "" ? null : expiries[Number(expiry)];
  const problems = [
    ...ipProblems(ipList),
    ...(rate.problem ? [rate.problem] : []),
    ...(rateCap !== null && rate.rate !== null && rate.rate > rateCap ? [`The token policy allows at most ${rateCap} requests a minute`] : []),
  ];
  const moved = picked !== null || ipsMoved || rateMoved;

  const save = async () => {
    setBusy(true);
    setError(null);
    try {
      await accessApi.update(g.id, {
        ...(picked !== null && { expires_at: picked.ms === null ? null : Date.now() + picked.ms }),
        ...(ipsMoved && { ip_allow: ipList }),
        ...(rateMoved && { rate_per_minute: rate.rate }),
      });
      setExpiry("");
      setSaved(true);
      refresh();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <Panel title="Limits">
      <form
        id="limits"
        className="space-y-4 p-5 text-[13px]"
        onSubmit={(e) => {
          e.preventDefault();
          if (moved && !problems.length && !busy) void save();
        }}
      >
        <label className="block max-w-md space-y-1.5">
          <span className="block text-[12px] text-subtle">Ends {g.expires_at ? `${when(g.expires_at)}` : "never"}</span>
          <select value={expiry} onChange={(e) => (setExpiry(e.target.value), setSaved(false))} className={`${input} w-full`} aria-label="Expiry">
            <option value="">Keep it</option>
            {expiries.map((x, i) => (
              <option key={x.label} value={String(i)}>
                {x.ms === null ? "Never" : `${x.label} from now (${when(Date.now() + x.ms)})`}
              </option>
            ))}
          </select>
        </label>
        <label className="block max-w-md space-y-1.5">
          <span className="block text-[12px] text-subtle">Only from these addresses (none: anywhere)</span>
          <input value={ips} onChange={(e) => (setIps(e.target.value), setSaved(false))} placeholder="203.0.113.7, 10.0.0.0/8" spellCheck={false} className={`${input} w-full font-mono text-[12px]`} aria-label="Only from" />
        </label>
        <label className="block max-w-xs space-y-1.5">
          <span className="block text-[12px] text-subtle">Requests a minute (none: {rateCap ?? "no limit"})</span>
          <input value={rateText} onChange={(e) => (setRateText(e.target.value), setSaved(false))} inputMode="numeric" className={`${input} w-full font-mono text-[12px]`} aria-label="Requests a minute" />
        </label>
        {problems.length > 0 && <ErrorNote error={problems.join(". ")} />}
        <ErrorNote error={error} />
        <div className="flex items-center gap-2">
          <button type="submit" disabled={!moved || problems.length > 0 || busy} className={primary}>
            {busy ? <span className="shimmer">Saving…</span> : "Save limits"}
          </button>
          {moved && (
            <button
              type="button"
              className={btn}
              onClick={() => {
                setExpiry("");
                setIps((g.ip_allow ?? []).join(", "));
                setRateText(g.rate_per_minute ? String(g.rate_per_minute) : "");
              }}
            >
              Reset
            </button>
          )}
          {saved && !moved && <span className="text-[12px] text-ok">Saved: from its next request.</span>}
        </div>
      </form>
    </Panel>
  );
}
