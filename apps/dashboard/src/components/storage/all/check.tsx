import { CircleAlert } from "lucide-react";
import { Popover, PopoverPopup, PopoverTrigger } from "@/components/agents/ui/popover";
import { agoMs, type Bucket, type StorageInfo } from "@/lib/storage-api";
import { saysDamaged } from "../../resource/bucket/damaged";

const DAY = 86_400_000;
/** What the check found wrong: files as they are now, by bucket. A server that doesn't count by bucket says only how many. */
export function damageOf({ scrub }: StorageInfo, buckets: readonly Bucket[]) {
  const of = buckets.flatMap((b) => (b.damaged ? [{ name: b.name, files: b.damaged }] : [])).sort((a, b) => b.files - a.files);
  return { of, files: scrub.files ?? Math.max(of.reduce((n, b) => n + b.files, 0), scrub.missing + scrub.mismatched), more: !!scrub.more };
}
const named = 3;
/** Only when something is wrong. */
export function Damage({ info, buckets, show }: { info: StorageInfo; buckets: readonly Bucket[]; show: (bucket: string) => void }) {
  const { of, files, more } = damageOf(info, buckets);
  if (!files) return null;
  const first = of.length > named + 1 ? of.slice(0, named) : of;
  const rest = of.length - first.length;
  return (
    <p className="bk-damaged" role="alert">
      <CircleAlert />
      <span>{saysDamaged(files, more)}{of.length > 0 && (of.length > 1 ? ":" : " in")}</span>{" "}
      {first.map((b, i) => (
        <span key={b.name}>
          {of.length > 1 && `${b.files.toLocaleString("en-US")} in `}
          <button type="button" onClick={() => show(b.name)}>
            {b.name}
          </button>
          {(i < first.length - 1 || rest > 0) && ", "}
        </span>
      ))}
      {rest > 0 && <span>and in {rest} more, marked below</span>}
    </p>
  );
}

const often = (every: number) => (every === 7 * DAY ? "every week" : every === DAY ? "every day" : `every ${Math.round(every / DAY)} days`);
/** When every file was last looked at. Being late is said, and isn't a fault of the files. */
export function checkedSays({ scrub }: StorageInfo, buckets: readonly Bucket[], now = Date.now()): string {
  const { last_at: at, every = 7 * DAY } = scrub;
  if (every === null) return at ? `Files were last checked ${agoMs(at)}` : "Files aren't checked on this roll";
  // Counted from the first bucket, before there was nothing to check.
  const since = at ?? Math.min(...buckets.map((b) => b.created_at));
  const late = now - since > every + DAY;
  if (at) return late ? `Files were last checked ${agoMs(at)}. That should happen ${often(every)}.` : damageOf({ scrub } as StorageInfo, buckets).files ? `Files checked ${agoMs(at)}` : `All files checked ${agoMs(at)}`;
  if (!buckets.length) return "";
  return late ? `Files have never been checked. That should happen ${often(every)}.` : "Files haven't been checked yet";
}
export function Checked({ info, buckets }: { info: StorageInfo; buckets: readonly Bucket[] }) {
  const says = checkedSays(info, buckets);
  return says ? <p className="sa-checked" title="Whether each file's contents are there, and as long as they should be">{says}</p> : null;
}

const usd = new Intl.NumberFormat("en-US", { style: "currency", currency: "USD", maximumFractionDigits: 4 });
export function Prices({ of: p }: { of: StorageInfo["pricing"] }) {
  const rows = [
    ["Stored", p.usd_per_gb_month, "a GB each month"],
    ["Traffic out", p.usd_per_gb_egress_internet, "a GB"],
    ["From the cache", p.usd_per_gb_egress_cached ?? 0, "a GB"],
    ["Inside roll", p.usd_per_gb_egress_internal, "a GB"],
    ["Reads", p.usd_per_million_class_b, "a million"],
    ["Writes", p.usd_per_million_class_a, "a million"],
  ] as const;
  return (
    <Popover>
      <PopoverTrigger className="sa-prices">Prices</PopoverTrigger>
      <PopoverPopup align="start" className="sa-price-list" aria-label="Prices">
        <dl>
          {rows.map(([name, price, per]) => (
            <div key={name}>
              <dt>{name}</dt>
              <dd>
                {price ? (
                  <>
                    <b>{usd.format(price)}</b> {per}
                  </>
                ) : (
                  <b>Free</b>
                )}
              </dd>
            </div>
          ))}
        </dl>
        <p>Deleting is free.</p>
      </PopoverPopup>
    </Popover>
  );
}
