import { accessApi, type Enterprise, type EnterpriseIdp } from "./access-api";
import { ApiError } from "./roll-api";

/** Whether a save was refused because somebody saved since the copy it was made on (409 `moved`). */
export const changedSince = (e: unknown) => e instanceof ApiError && e.status === 409 && e.code === "moved";

const bare = (issuer: string) => issuer.replace(/\/$/, "");
/** Whether two entries are the same provider: its issuer, and its tenant there. */
export const sameIdp = (a: EnterpriseIdp, b: EnterpriseIdp) => bare(a.issuer) === bare(b.issuer) && (a.tenant ?? "") === (b.tenant ?? "");

/**
 * Changes the list of trusted providers. It's saved whole, so it's read right before and `change` goes
 * on what's there now: a provider somebody stopped trusting since this page opened stays out.
 */
export async function changeIdps(change: (now: EnterpriseIdp[]) => EnterpriseIdp[]): Promise<Enterprise> {
  for (let again = true; ; again = false) {
    const now = await accessApi.enterprise();
    const next = change(now.idps);
    if (JSON.stringify(next) === JSON.stringify(now.idps)) return now;
    try {
      return { ...now, ...(await accessApi.setIdps(next, now.version)) };
    } catch (e) {
      if (!again || !changedSince(e)) throw e;
    }
  }
}

/** `idp` trusted, in place of the same provider as this page showed it (`seen`). One it didn't show is somebody's since: said, never replaced. */
export function withIdp(now: EnterpriseIdp[], idp: EnterpriseIdp, seen: EnterpriseIdp[]): EnterpriseIdp[] {
  const [there, before] = [now, seen].map((l) => l.find((x) => sameIdp(x, idp)));
  if (there && JSON.stringify(there) !== JSON.stringify(before)) throw new Error("Somebody changed this provider since you opened this page. It's in the list as it is now: look at it before you replace it.");
  return [...now.filter((x) => !sameIdp(x, idp)), idp];
}
