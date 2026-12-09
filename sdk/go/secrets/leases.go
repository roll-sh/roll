package secrets

// When a watch renews a dynamic credential's lease (docs/secrets.md, "Renewing leases"), as
// `roll run --watch` and the TypeScript, Python, Java, .NET and Ruby clients do.
// sdk/testdata/lease-schedule.json holds the cases every one of them checks. Times are ms; an end
// of 0 is one the answer didn't say (a server before `lease_ends`).

const (
	renewEveryMs = 600_000
	retryFirstMs = 1000.0
	retryMaxMs   = 60_000.0
)

// renewIn is the wait before renewing a lease that ends at end, from now: two thirds of the life
// it has left (as Vault Agent's), at least a second; false once it has ended. Without an end,
// every.
func renewIn(end, now, every int64) (int64, bool) {
	if end == 0 {
		return every, true
	}
	if end <= now {
		return 0, false
	}
	return max(1000, (end-now)*2/3), true
}

// retryIn is the wait before trying a renewal again after failures in a row: 1 s doubling up to a
// minute, with jitter (random in [0, 1): between half and all of it), at least a 429's
// Retry-After (retryAfter, 0 for none), and never past half the life left, so a lease is tried
// several times before it ends; false once it has ended.
func retryIn(failures int, end, now, retryAfter int64, random float64) (int64, bool) {
	d := min(retryMaxMs, retryFirstMs*float64(int64(1)<<min(max(failures-1, 0), 20)))
	wait := int64(d/2 + random*d/2)
	wait = max(wait, retryAfter)
	if end == 0 {
		return wait, true
	}
	if end <= now {
		return 0, false
	}
	return min(wait, max(1000, (end-now)/2)), true
}

// retryable says whether a renewal that failed with status (0: no answer) is tried again: no
// answer, a 429 or a 5xx. Any other refusal won't change by asking again (the lease ended, can't
// live longer, or isn't the caller's to renew): it ends when it's due.
func retryable(status int) bool {
	return status == 0 || status == 429 || status >= 500
}

// rereads says whether a renewal refused with status means the lease can't be renewed but a new
// read can issue another credential: a 400 (GitHub App tokens, cloud access tokens and AWS
// sessions don't renew) or a 409 (it has ended, or would outlive its 30 days). The watch then reads
// its folder again, at the renewal's time, well before the lease ends.
func rereads(status int) bool {
	return status == 400 || status == 409
}
