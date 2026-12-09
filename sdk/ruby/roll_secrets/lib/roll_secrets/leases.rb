# frozen_string_literal: true

module RollSecrets
  # When a watch renews a dynamic credential's lease (docs/secrets.md, "Renewing leases"), as +roll
  # run --watch+ and the other clients do; sdk/testdata/lease-schedule.json holds the cases every
  # one of them checks. Times are ms. :nodoc:
  module Leases
    RENEW_EVERY_MS = 600_000

    module_function

    # The wait before renewing a lease that ends at +ends+, from +now+: two thirds of the life it
    # has left (as Vault Agent's), at least a second; nil once it has ended. Without an end, +every+.
    def renew_in(ends, now, every = RENEW_EVERY_MS)
      return every if ends.nil?
      return nil if ends <= now

      [1000, (ends - now) * 2 / 3].max
    end

    # The wait before trying a renewal again after +failures+ in a row: 1 s doubling up to a
    # minute, with jitter (+random+ in [0, 1): between half and all of it), at least a 429's
    # Retry-After (+retry_after+, ms), and never past half the life left, so a lease is tried
    # several times before it ends; nil once it has ended.
    def retry_in(failures, ends, now, retry_after, random)
      d = [60_000.0, 1000.0 * 2**[[failures - 1, 0].max, 20].min].min
      wait = (d / 2 + random * d / 2).floor
      wait = [wait, retry_after].max if retry_after
      return wait if ends.nil?
      return nil if ends <= now

      [wait, [1000, (ends - now) / 2].max].min
    end

    # Whether a renewal that failed with +status+ (0: no answer) is tried again: no answer, a 429
    # or a 5xx. Any other refusal won't change by asking again (the lease ended, can't live longer,
    # or isn't the caller's to renew): it ends when it's due.
    def retryable?(status)
      status.zero? || status == 429 || status >= 500
    end

    # Whether a renewal refused with +status+ means the lease can't be renewed but a new read can
    # issue another credential: a 400 (GitHub App tokens, cloud access tokens and AWS sessions
    # don't renew) or a 409 (it has ended, or would outlive its 30 days). The watch then reads its
    # folder again, at the renewal's time, well before the lease ends.
    def rereads?(status)
      [400, 409].include?(status)
    end
  end
end
