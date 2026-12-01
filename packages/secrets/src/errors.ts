/**
 * An answer that isn't 2xx: the API's `error`, its `code` (`approval_required`, `conflict`…) and the
 * status; `retryAfter` is a 429's `Retry-After` in seconds, when it gave one.
 */
export class SecretsError extends Error {
  override readonly name = "SecretsError";
  readonly status: number;
  readonly code: string | null;
  readonly retryAfter: number | null;

  constructor(message: string, status: number, code: string | null = null, retryAfter: number | null = null) {
    super(message);
    this.status = status;
    this.code = code;
    this.retryAfter = retryAfter;
  }
}
