/**
 * The part of roll storage's IAM client (`storage-iam.ts`, which re-exports it) that the console
 * sign-in needs on every storage page: reading IAM's string booleans and numbers, a password's
 * problems under a policy, a sign-in code as typed. The whole client loads with the pages that
 * manage IAM.
 */

type Opt = string | null | undefined;

/** IAM's booleans are strings. */
export const bool = (x: unknown) => x === true || x === "true";

/** IAM's numbers are strings; `null` when absent or not a number. */
export function num(x: unknown): number | null {
  if (x == null || x === "") return null;
  const n = Number(x);
  return Number.isFinite(n) ? n : null;
}

export interface PasswordPolicy {
  MinimumPasswordLength?: Opt;
  RequireSymbols?: Opt;
  RequireNumbers?: Opt;
  RequireUppercaseCharacters?: Opt;
  RequireLowercaseCharacters?: Opt;
  AllowUsersToChangePassword?: Opt;
  ExpirePasswords?: Opt;
  MaxPasswordAge?: Opt;
  PasswordReusePrevention?: Opt;
  HardExpiry?: Opt;
}

/** The symbols IAM password policies count. */
export const PASSWORD_SYMBOLS = "!@#$%^&*()_+-=[]{}|'";

/**
 * What a password misses, under the account's policy (or IAM's default rules without one: 8–128
 * characters with three of uppercase, lowercase, digits and symbols). The server checks again.
 */
export function passwordProblems(pw: string, policy: PasswordPolicy | null): string[] {
  const out: string[] = [];
  const has = {
    upper: /[A-Z]/.test(pw),
    lower: /[a-z]/.test(pw),
    digit: /[0-9]/.test(pw),
    symbol: [...pw].some((c) => PASSWORD_SYMBOLS.includes(c)),
  };
  if (pw.length > 128) out.push("at most 128 characters");
  if (!policy) {
    if (pw.length < 8) out.push("at least 8 characters");
    if (Object.values(has).filter(Boolean).length < 3) out.push("three of: uppercase, lowercase, digits, symbols");
    return out;
  }
  const min = num(policy.MinimumPasswordLength) ?? 6;
  if (pw.length < min) out.push(`at least ${min} characters`);
  if (bool(policy.RequireUppercaseCharacters) && !has.upper) out.push("an uppercase letter");
  if (bool(policy.RequireLowercaseCharacters) && !has.lower) out.push("a lowercase letter");
  if (bool(policy.RequireNumbers) && !has.digit) out.push("a digit");
  if (bool(policy.RequireSymbols) && !has.symbol) out.push(`a symbol (${PASSWORD_SYMBOLS})`);
  return out;
}

/** A 6-digit sign-in code, as typed (spaces dropped). */
export const cleanCode = (v: string) => v.replace(/\D/g, "").slice(0, 6);
