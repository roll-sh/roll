/** What a failure says, for a note: an Error's message, or the thing itself as text. */
export const errorText = (e: unknown) => (e instanceof Error ? e.message : String(e));

const CODES: Record<string, string> = {
  "401": "you're signed out here: sign in again",
  unauthorized: "you're signed out here: sign in again",
  "403": "your account isn't allowed to",
  forbidden: "your account isn't allowed to",
  "404": "roll couldn't find it",
  not_found: "roll couldn't find it",
  "429": "too many requests at once: wait a moment",
  too_many_requests: "too many requests at once: wait a moment",
};

/**
 * A failure's text in words. rolld says what went wrong; where all that arrived is a code
 * (`not_found`), a bare status ("502 Bad Gateway", a proxy's) or roll's own fault by its number,
 * this says what it means.
 */
export function inWords(text: string): string {
  const t = text.trim();
  const fault = /^internal error\b(?: (\(ref \w+\)))?/i.exec(t);
  if (fault) return ["something went wrong on roll's side", fault[1]].filter(Boolean).join(" ");
  const status = /^(\d{3})( [A-Za-z' -]+)?$/.exec(t)?.[1];
  const known = CODES[status ?? t];
  if (known) return known;
  if (status) return status[0] === "5" ? `something went wrong on roll's side (${status})` : `roll didn't take it (${status})`;
  return /^[a-z]+(_[a-z]+)+$/.test(t) ? `roll didn't take it (${t})` : t;
}
