import { formatCount } from "@/lib/format-count";
import { useKnown } from "@/lib/known";
import { redisApi } from "@/lib/redis-api";
import { money } from "../spend";
import { lasted } from "../trace";
import { pathOf, type Db } from "./data";
import { bytes } from "./words";

const DAY = 86_400;
const spans = [[1, "Last day"], [7, "7 days"], [30, "30 days"]] as const;

/** How long it was awake and the most memory it held then: what its bill for memory comes from. */
export function useAwake(db: Db) {
  const { value } = useKnown(`${pathOf(db.id)}/usage`, { every: 60_000, read: () => Promise.all(spans.map(([days]) => redisApi.usage(db.id, days))) });
  // A stretch it hasn't lived through yet would say the same as the one before.
  const age = Date.now() / 1000 - db.created_at;
  const lived = value?.filter((_, i) => i === 0 || age > spans[i - 1][0] * DAY);
  return lived?.some((u) => u.active_seconds) ? lived : undefined;
}

/** `used`: what it did, too, where no bill beside it says so. */
export function Awake({ of, used }: { of: NonNullable<ReturnType<typeof useAwake>>; used?: boolean }) {
  return (
    <table className="rd-awake">
      <thead>
        <tr>
          <td />
          {of.map((u, i) => (
            <th key={u.days} scope="col">
              {spans[i][1]}
            </th>
          ))}
        </tr>
      </thead>
      <tbody>
        <tr>
          <th scope="row">Awake</th>
          {of.map((u) => (
            <td key={u.days}>{u.active_seconds ? lasted(Math.max(60, u.active_seconds)) : "–"}</td>
          ))}
        </tr>
        <tr>
          <th scope="row">Most memory</th>
          {of.map((u) => (
            <td key={u.days}>{u.peak_memory_bytes ? bytes(u.peak_memory_bytes) : "–"}</td>
          ))}
        </tr>
        {used && (
          <>
            <tr>
              <th scope="row">Commands</th>
              {of.map((u) => (
                <td key={u.days}>{formatCount(u.commands)}</td>
              ))}
            </tr>
            <tr>
              <th scope="row">Traffic in</th>
              {of.map((u) => (
                <td key={u.days}>{bytes(u.net_in_bytes)}</td>
              ))}
            </tr>
            <tr>
              <th scope="row">Traffic out</th>
              {of.map((u) => (
                <td key={u.days}>{bytes(u.net_out_bytes)}</td>
              ))}
            </tr>
            <tr>
              <th scope="row">Stored</th>
              {of.map((u) => (
                <td key={u.days}>{bytes(u.storage_bytes)}</td>
              ))}
            </tr>
            <tr>
              <th scope="row">At AWS prices</th>
              {of.map((u) => (
                <td key={u.days}>{money(u.cost.total_usd)}</td>
              ))}
            </tr>
          </>
        )}
      </tbody>
    </table>
  );
}
