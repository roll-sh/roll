/**
 * When a watch renews a dynamic credential's lease (docs/secrets.md, "Renewing leases"), as `roll
 * run --watch` and the Go, Python, Java, .NET and Ruby clients do. sdk/testdata/lease-schedule.json
 * holds the cases every one of them checks. Times are ms.
 */

/** How often a lease whose end the answer didn't say (a server before `lease_ends`) is renewed. */
export const RENEW_EVERY_MS = 600_000;
const RETRY_FIRST_MS = 1000;
const RETRY_MAX_MS = 60_000;

/**
 * The wait before renewing a lease that ends at `end`, from `now`: two thirds of the life it has
 * left (as Vault Agent's), at least a second. null once it has ended. Without an end, `every`.
 */
export function renewIn(end: number | null, now: number, every = RENEW_EVERY_MS): number | null {
  if (end === null) return every;
  if (end <= now) return null;
  return Math.max(1000, Math.floor(((end - now) * 2) / 3));
}

/**
 * The wait before trying a renewal again after `failures` in a row: 1 s doubling up to a minute,
 * with jitter (`random` in [0, 1): between half and all of it), at least a 429's Retry-After
 * (`retryAfter`, ms), and never past half the life left, so a lease is tried several times before
 * it ends. null once it has ended.
 */
export function retryIn(failures: number, end: number | null, now: number, retryAfter: number | null, random: number): number | null {
  const d = Math.min(RETRY_MAX_MS, RETRY_FIRST_MS * 2 ** Math.min(Math.max(failures - 1, 0), 20));
  let wait = Math.floor(d / 2 + (random * d) / 2);
  if (retryAfter !== null) wait = Math.max(wait, retryAfter);
  if (end === null) return wait;
  if (end <= now) return null;
  return Math.min(wait, Math.max(1000, Math.floor((end - now) / 2)));
}

/**
 * Whether a renewal that failed with `status` (0: no answer) is tried again: no answer, a 429 or a
 * 5xx. Any other refusal won't change by asking again (the lease ended, can't live longer, or isn't
 * the caller's to renew): it ends when it's due.
 */
export const retryable = (status: number) => status === 0 || status === 429 || status >= 500;

/**
 * Whether a renewal refused with `status` means the lease can't be renewed but a new read can issue
 * another credential: a 400 (GitHub App tokens, cloud access tokens and AWS sessions don't renew)
 * or a 409 (it has ended, or would outlive its 30 days). The watch then reads its folder again, at
 * the renewal's time, well before the lease ends.
 */
export const rereads = (status: number) => status === 400 || status === 409;
