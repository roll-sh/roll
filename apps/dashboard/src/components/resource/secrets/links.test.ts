import { describe, expect, it } from "vitest";
import type { LinkField, LinkMode } from "@/lib/secrets-api";
import { alsoAsks, gives, logins, optionsOf } from "./links";

const field = (f: string, suggest: string, modes: LinkMode[], secret: boolean, credential?: string): LinkField => ({ field: f, label: f, modes, secret, suggest, credential });
const postgres = [
  field("url", "DATABASE_URL", ["live"], true),
  field("host", "PGHOST", ["live"], false),
  field("user", "PGUSER", ["live"], false),
  field("role_url", "DATABASE_URL", ["managed", "dynamic"], true, "role"),
  field("role_user", "PGUSER", ["managed", "dynamic"], false, "role"),
];
const bucket = [field("bucket", "S3_BUCKET", ["live"], false), field("access_key_id", "AWS_ACCESS_KEY_ID", ["managed", "dynamic"], false, "key"), field("secret_access_key", "AWS_SECRET_ACCESS_KEY", ["managed", "dynamic"], true, "key")];

describe("what a link takes", () => {
  it("offers the database's own login only when it's chosen", () => {
    expect(logins(postgres)).toEqual(["managed", "dynamic", "live"]);
    expect(gives(postgres, "managed").map((f) => f.field)).toEqual(["host", "role_url", "role_user"]);
    expect(gives(postgres, "live").map((f) => f.field)).toEqual(["url", "host", "user"]);
    expect(logins(bucket)).toEqual(["managed", "dynamic"]);
    expect(logins([postgres[0]])).toEqual([]);
  });
  it("says only what was said, as the server takes it", () => {
    const of = (kind: string, login: LinkMode, v: Record<string, string>) => optionsOf(alsoAsks(kind, login, [], v), v);
    expect(of("postgres", "managed", {})).toBeUndefined();
    // The server's own answer for a bucket is a key that writes: reading is said.
    expect(of("bucket", "managed", {})).toEqual({ permission: "read" });
    expect(of("bucket", "managed", { permission: "write" })).toBeUndefined();
    expect(of("bucket", "dynamic", {})).toEqual({ permission: "read", ttl_minutes: 60 });
    expect(of("saas", "managed", { rotate_days: "" })).toBeUndefined();
    expect(of("github_app", "dynamic", { repositories: "storefront, docs", permissions: "contents:read" })).toEqual({ repositories: ["storefront", "docs"], permissions: { contents: "read" }, ttl_minutes: 60 });
    expect(of("kubernetes", "dynamic", { namespace: "ci", account: "generated", role_rules: '[{"verbs":["get"]}]', service_account: "left-over" })).toEqual({ namespace: "ci", role_rules: [{ verbs: ["get"] }], ttl_minutes: 60 });
  });
});
