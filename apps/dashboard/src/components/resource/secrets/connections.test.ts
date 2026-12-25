import { describe, expect, it } from "vitest";
import { asksOf, bodyOf, connections, kindOf, neither, standing } from "./connections";

const sent = (id: string, v: Record<string, string>) => bodyOf(kindOf(id)!, v, asksOf(kindOf(id)!, false));

describe("a new source, as the server takes it", () => {
  it("sends lists, numbers and maps, and leaves out what's empty", () => {
    expect(sent("github-app", { name: "deploy", app_id: "12", installation_id: "34", private_key: "k", repositories: "web, api", permissions: "contents:read, pull_requests:write", api_base: "" })).toEqual({ name: "deploy", app_id: 12, installation_id: 34, private_key: "k", repositories: ["web", "api"], permissions: { contents: "read", pull_requests: "write" } });
    expect(sent("postgres", { name: "db", url: "postgres://a:b@c/d", roles: "", group: "app_rw", gateway: "" })).toEqual({ name: "db", url: "postgres://a:b@c/d", roles: [], group: "app_rw" });
  });
  it("puts a vendor's own fields in its target, and a gateway's reach nowhere", () => {
    expect(sent("gitlab", { name: "gl", "target.project": "acme/web", "target.scopes": "read_api", credential: "t", "target.access_level": "40" })).toEqual({ name: "gl", vendor: "gitlab", credential: "t", target: { project: "acme/web", scopes: ["read_api"], access_level: 40 } });
    expect(sent("gateway", { name: "vpc", _allow: "10.0.0.0/8:5432", token: "yes" })).toEqual({ name: "vpc", token: true });
  });
  it("needs one of two ways", () => {
    expect(neither(kindOf("postgres")!, { roles: "", group: " " })).toBe(true);
    expect(neither(kindOf("postgres")!, { roles: "", group: "app_rw" })).toBe(false);
  });
});

it("says a database can't be reached while its gateway is offline", () => {
  const at = { created_at: 1, created_by: "usr_1" };
  const all = connections({ "outside-databases": [{ id: "odb_1", name: "orders", host: "h", roles: [], gateway: "sgw_1", ...at }], gateways: [{ id: "sgw_1", name: "office", ...at, status: { online: false, allow: [] } }] });
  expect(standing(all[0], all)).toMatchObject({ bad: true, fix: "gateway" });
});
