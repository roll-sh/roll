import type { Environment } from "@/lib/secrets-api";
import { readers, useFollowers, type User } from "./used";
import { listed } from "./words";

/** What takes the new value, said before it's saved. */
export function Takes({ services, envs, path }: { services: readonly User[]; envs: string[]; path: string }) {
  const who = readers(services, path, envs);
  const follow = useFollowers(who, envs).value;
  if (!who.length || !follow) return null;
  const now = who.filter((s) => follow.includes(s.id)).map((s) => s.name);
  const later = who.filter((s) => !follow.includes(s.id)).map((s) => s.name);
  return (
    <p className="sk-takes">
      {[now.length > 0 && `${listed(now)} ${now.length === 1 ? "deploys" : "deploy"} again with it`, later.length > 0 && `${listed(later)} ${later.length === 1 ? "takes" : "take"} it with ${later.length === 1 ? "its" : "their"} next deploy`].filter(Boolean).join(". ")}
    </p>
  );
}

/** Where somebody else has to say yes, whoever changes it can tell them why. */
export function Why({ envs, into, value, set }: { envs: readonly Environment[]; into: readonly string[]; value: string; set: (v: string) => void }) {
  const asks = envs.filter((e) => into.includes(e.slug) && e.protected && e.approvals > 0);
  if (!asks.length) return null;
  return (
    <span className="sk-typed">
      <input data-words aria-label="Why" value={value} maxLength={500} placeholder={`Why, for whoever approves it in ${listed(asks.map((e) => e.name))}`} onChange={(e) => set(e.target.value)} />
    </span>
  );
}
