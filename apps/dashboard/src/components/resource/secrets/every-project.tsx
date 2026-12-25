import type { Guardrails } from "@roll/secrets/types";
import { secretsPolicyReport, type PolicyReport } from "@/lib/secrets-api";
import { useKnown } from "@/lib/known";
import { Group } from "../../access/group";
import { Link } from "../../link";
import { cardHref, changed } from "../address";
import { Line, Lines, Setting } from "../settings";
import { ISSUE_TITLE } from "@/lib/secrets-issues";
import { foundElse } from "./found";
import { kindName } from "./syncs";
import { listed, many } from "./words";

/** What every project keeps to, as [what, how]: only what this server has set. */
const kept = (g: Guardrails): [string, string][] =>
  [
    g.production_approvals !== null && ["Production is protected", `At least ${many(g.production_approvals, "approval")}`],
    g.step_up_protected && ["Protected environments ask people to sign in again", "Always"],
    g.leaks_rotate === "managed" && ["Keys roll made are replaced when they leak", "Always"],
    g.no_breakglass && ["Skipping the check before a push", "Nobody"],
    g.sync_kinds && ["Secrets may be sent to", g.sync_kinds.length ? listed(g.sync_kinds.map((k) => kindName(k))) : "Nowhere"],
    g.no_stored_cloud_keys && ["Syncs with a stored AWS, Google or Azure key", "None"],
    g.max_token_days !== null && ["Tokens that open secrets last", `At most ${many(g.max_token_days, "day")}`],
  ].filter((x): x is [string, string] => !!x);

/**
 * What holds for the secrets of every project on this server, and what doesn't meet it yet. For the
 * page about every token's rules: an admin's. It's set with `roll secrets policy set`; without any it's not there.
 */
export function SecretsEverywhere({ person }: { person: (id: string) => string | undefined }) {
  const { value } = useKnown<PolicyReport>("/v1/secrets/policy/report", { read: secretsPolicyReport });
  const rules = value ? kept(value.policy) : [];
  if (!value || !rules.length) return null;
  const below = value.projects.flatMap((p) => p.findings.map((f) => ({ p, f, said: foundElse(f) })));
  return (
    <Group title="Secrets" says="Every project keeps to these and may be stricter. Change them with roll secrets policy set.">
      {rules.map(([name, how]) => (
        <Setting key={name} name={name} control={<span className="text-soft">{how}</span>} />
      ))}
      {below.length + value.grants.length > 0 && (
        <Setting name="From before these rules" hint="They go on as they are. The next change to one has to meet them.">
          <Lines>
            {below.map(({ p, f, said }) => (
              <Line key={[p.project, f.environment, f.path, f.key, f.detail].join()}>
                <Link href={cardHref(p.project, "secrets", changed({}, said?.go ?? {}))} className="text-accent hover:underline">
                  {p.project_name}
                </Link>{" "}
                {said ? `${said.name}. ${said.says}` : ISSUE_TITLE[f.issue]}
              </Line>
            ))}
            {value.grants.map((g) => (
              <Line key={g.id}>
                {g.name}, {g.kind === "oauth" ? "a connection" : "a token"} of {g.user ? (person(g.user) ?? "somebody") : "the server's own account"}.{" "}
                {g.expires_at === null ? "It never ends" : `It ends on ${new Date(g.expires_at).toLocaleDateString("en-US", { year: "numeric", month: "short", day: "numeric" })}`}
              </Line>
            ))}
          </Lines>
        </Setting>
      )}
    </Group>
  );
}
