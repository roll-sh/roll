import type { IamPolicy } from "@/lib/storage-api";

type Statement = { Effect?: unknown; Principal?: unknown; Action?: unknown; Resource?: unknown; Condition?: Record<string, Record<string, unknown>> };
const list = (v: unknown) => (v === undefined ? [] : [v].flat()).filter((x) => typeof x === "string");
/** What S3 counts as a fixed place or account, so a rule for everybody that's held to one isn't public. */
const fixed = /^(aws:(source(arn|vpc|vpce|owner|account)|principal(account|arn|orgid)|userid)|s3:dataaccesspointaccount)$/i;
/** `/8` and narrower (`/32` in IPv6): anything wider is everybody. */
const narrow = (range: string) => {
  const [ip, bits] = range.split("/");
  return bits === undefined || Number(bits) >= (ip.includes(":") ? 32 : 8);
};
/** Whether an ARN pattern can be about a file in the folder. */
const about = (pattern: string, bucket: string, folder: string) => {
  const start = pattern.split(/[*?$]/)[0];
  const all = `arn:aws:s3:::${bucket}/${folder}`;
  return pattern === "*" || start.startsWith(all) || (all.startsWith(start) && start !== pattern);
};
/**
 * From where a policy lets anyone open a folder's files, though it isn't public: a private folder doesn't
 * stop such a rule. Networks by their range, `"some"` for what has no short name.
 */
export function networks(policy: IamPolicy | null, bucket: string, folder: string): string[] {
  const out = new Set<string>();
  for (const s of [policy?.Statement ?? []].flat() as Statement[]) {
    const who = s.Principal === "*" || (!!s.Principal && typeof s.Principal === "object" && Object.values(s.Principal).some((p) => list(p).includes("*")));
    if (s.Effect !== "Allow" || !who) continue;
    if (!list(s.Action).some((a) => /^(\*|s3:(\*|get\*|getobject\*?))$/i.test(a)) || !list(s.Resource).some((r) => about(r, bucket, folder))) continue;
    const ranges = Object.entries(s.Condition?.IpAddress ?? {}).flatMap(([key, v]) => (key.toLowerCase() === "aws:sourceip" ? list(v) : []));
    if (ranges.length && ranges.every(narrow)) ranges.forEach((r) => out.add(r));
    else if (Object.entries(s.Condition ?? {}).some(([op, keys]) => /^(StringEquals|StringLike|Arn(Equals|Like))/.test(op) && !op.endsWith("IfExists") && Object.keys(keys).some((k) => fixed.test(k)))) out.add("some");
  }
  return [...out];
}
/** "Open to 10.0.0.0/8 through the bucket's policy". */
export function openTo(from: readonly string[]) {
  const named = from.filter((f) => f !== "some");
  const [first, second] = named;
  const who = !named.length ? "some networks or accounts" : named.length === 1 ? first : named.length === 2 ? `${first} and ${second}` : `${first} and ${named.length - 1} more networks`;
  return from.length ? `Open to ${who} through the bucket's policy` : undefined;
}
