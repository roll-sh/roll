import { useEffect, useState } from "react";
import { accessApi, expiriesUnder, ipProblems, MAX_RATE, type Grant, type Policy } from "@/lib/access-api";
import { toDo } from "@/lib/reauth";
import { nextOf } from "../resource/doing";
import { Amount, Pick, Setting, TextField, useKept } from "../resource/settings";
import { Group } from "./group";

/** An end that's a date, as people read it. */
const when = (ms: number) => new Date(ms).toLocaleDateString("en-US", { year: "numeric", month: "short", day: "numeric" });
const addresses = (text: string) => text.split(/[\s,]+/).filter(Boolean);
type Held = { expires_at: number | null; ip_allow: string[]; rate_per_minute: number | null };
type Limits = Partial<Held>;

/**
 * A token's limits, changed where the checkup sends you ("Give it an expiry", "Limit addresses",
 * "Limit its rate"): when it ends, the addresses it's used from, and its requests a minute, within
 * the token policy. Each is saved as it's changed, with the way back, and holds from the token's next
 * request; its secret stays.
 */
export function TokenLimits({ g, refresh }: { g: Grant; refresh: () => Promise<unknown> }) {
  const [policy, setPolicy] = useState<Policy | null>(null);
  useEffect(() => {
    accessApi.policy().then(setPolicy, () => {});
  }, []);
  const { kept, save, done } = useKept();
  // What was typed goes back to what holds when it isn't saved.
  const [back, setBack] = useState(0);
  const cap = policy?.max_rate_per_minute ?? null;
  const now: Held = { expires_at: g.expires_at, ip_allow: g.ip_allow ?? [], rate_per_minute: g.rate_per_minute ?? null };
  const set = (to: Limits, say: string) => {
    const put = (limits: Limits) => toDo(`Change what holds for ${g.name}`, () => accessApi.update(g.id, limits)).then(refresh);
    const was = Object.fromEntries(Object.keys(to).map((k) => [k, now[k as keyof Held]])) as Limits;
    void save(() => put(to), { say, undo: () => put(was), back: () => setBack((n) => n + 1) });
  };
  const ends = [
    ["", g.expires_at ? when(g.expires_at) : "Never"] as const,
    ...expiriesUnder(policy)
      .map((x, i) => [String(i), x] as const)
      .filter(([, x]) => x.ms !== null || g.expires_at !== null)
      .map(([i, x]) => [i, x.ms === null ? "Never" : `${x.label} from now`] as const),
  ];
  return (
    <Group title="Limits">
      <Setting
        name="Ends"
        control={
          <Pick
            label="When it ends"
            value=""
            options={ends}
            onChange={(i) => {
              const { ms } = expiriesUnder(policy)[Number(i)];
              const at = ms === null ? null : Date.now() + ms;
              set({ expires_at: at }, at === null ? "It never ends now" : `It ends on ${when(at)}`);
            }}
          />
        }
      />
      <Setting
        name="Works from"
        hint="Addresses or networks, with commas between them. Empty is anywhere."
        control={
          <TextField
            key={back}
            name="Addresses it works from"
            value={now.ip_allow.join(", ")}
            placeholder="Anywhere"
            wrong={(v) => ipProblems(addresses(v))[0]}
            save={(v) => {
              const ip_allow = addresses(v);
              if (ip_allow.join() !== now.ip_allow.join()) set({ ip_allow }, ip_allow.length ? "It works only from there now" : "It works from anywhere now");
            }}
          />
        }
      />
      <Setting
        name="Requests a minute"
        hint={cap !== null ? `The policy allows ${cap.toLocaleString("en-US")} at most.` : undefined}
        control={
          <Amount
            key={back}
            value={now.rate_per_minute}
            unit="at most"
            label="Requests a minute"
            onChange={(v) => {
              const rate_per_minute = v && Math.max(1, Math.min(Math.round(v), cap ?? MAX_RATE));
              set({ rate_per_minute }, rate_per_minute === null ? "It has no limit of its own now" : `It makes ${rate_per_minute.toLocaleString("en-US")} requests a minute at most now`);
            }}
          />
        }
      />
      {kept && (
        <p key={kept.n} role={kept.failed ? "alert" : "status"} className={`flex flex-wrap items-center gap-x-3 gap-y-1 border-t border-line py-3 text-[13px] ${kept.failed ? "text-danger" : "text-muted"}`}>
          {kept.from === undefined ? kept.say : <span className="shimmer">Saving…</span>}
          {kept.undo && (
            <button
              type="button"
              className="font-medium text-fg hover:underline"
              onClick={() => {
                kept.undo!();
                done();
              }}
            >
              {kept.failed ? nextOf(kept) : "Undo"}
            </button>
          )}
        </p>
      )}
    </Group>
  );
}
