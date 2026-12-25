import { describe, expect, it } from "vitest";
import type { Finding } from "@/lib/secrets-api";
import { foundElse } from "./found";

const of = (issue: Finding["issue"], detail: string, more: Partial<Finding> = {}) => foundElse({ issue, level: "warning", environment: "", path: "/", key: "id_1", detail, ...more } as Finding);

// The texts are the ones roll-secrets/src/{health,identities,sinks,backup}.rs write.
describe("findings about something that isn't a secret", () => {
  it("names it and leads to where it's put right", () => {
    expect(of("identity_any_ref", "identity deploy takes any branch, tag or environment of its repository (repo:acme/shop:*): a job on any branch anyone who may push there makes logs in. Narrow its subject")).toMatchObject({ name: "deploy", go: { place: "machines", item: "id_1" } });
    expect(of("sink_failing", "the audit stream to logs.example.com has failed for 42 minutes and keeps its rows until it takes them: 401")).toMatchObject({ name: "logs.example.com", go: { place: "settings", item: "record" } });
    expect(of("backup_left", "took a backup on 2026-12-01 and may no longer back the project up: CA internal: re-issue it (its key left in the backup); SaaS rotator openai: rotate its credential at its service", { key: "usr_9" })).toMatchObject({ person: "usr_9", says: "Has a backup with CA internal and SaaS rotator openai in it. Replace them", go: { place: "keys" } });
    expect(of("off_policy", "roll secrets' policy keeps production protected with at least 2 approvals; it has 1 approval", { key: "", environment: "production" })).toMatchObject({ name: "Production", go: { env: "production" } });
  });
  it("leads a database's leaked password to the database's own page", () => {
    const resource = { kind: "redis", ref: "rdb_1", name: "cache", public: true };
    expect(of("resource_leaked", "The password of cache was found in public. Reset it.", { key: "rdb_1", resource })).toMatchObject({ name: "cache", does: "Reset", go: { card: "redis:rdb_1", place: "settings", item: "who" } });
    // Only said to be public where it is.
    expect(of("resource_leaked", "The password of shop's branch staging was found in a repository. Reset it.", { key: "prj_1/br_1", resource: { kind: "postgres", ref: "prj_1", name: "shop", branch: "staging", public: false } })).toMatchObject({ name: "shop, branch staging", says: "Its password was found in a repository", go: { branch: "staging" } });
  });
  it("tells what an admin can take over from what has to be made again", () => {
    expect(of("operator_made", "identity deploy made by the operator account: adopt it from your session", { adopt: "identity" })).toMatchObject({ name: "deploy", adopt: "identity" });
    expect(of("operator_made", "AWS role shop-prod registered by the operator account: it acts whoever registered it", { adopt: "aws_role" })).toMatchObject({ name: "shop-prod", adopt: "aws_role" });
    const link = of("operator_made", 'share link "for the printer" made by the operator account: revoke it');
    expect(link).toMatchObject({ name: "for the printer", go: { place: "links" } });
    expect(link?.adopt).toBeUndefined();
  });
});
