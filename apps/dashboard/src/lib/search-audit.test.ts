import { describe, expect, it } from "vitest";
import { auditActors, auditRow, eventLabel, type AuditEntry } from "./search-audit";

describe("auditRow", () => {
  it("reads Elasticsearch's entries", () => {
    const denied = auditRow({
      at_ms: 1,
      event: "access_denied",
      entry: { "event.action": "access_denied", "user.name": "bob", "origin.address": "10.0.0.7:5544", action: "indices:data/read/search", indices: ["secret"] },
    });
    expect(denied).toMatchObject({ failure: true, user: "bob", address: "10.0.0.7:5544", action: "indices:data/read/search", target: "secret" });
    const failed = auditRow({ at_ms: 2, event: "authentication_failed", entry: { "user.name": "bob", "url.path": "/_search", "request.method": "GET" } });
    expect(failed).toMatchObject({ failure: true, user: "bob", action: "GET /_search", target: null });
    const put = auditRow({ at_ms: 3, event: "security_config_change", entry: { "event.action": "put_user", put: { user: { name: "bob", has_password: true } } } });
    expect(put).toMatchObject({ failure: false, action: "put_user", target: "user bob" });
    const key = auditRow({ at_ms: 4, event: "security_config_change", entry: { "event.action": "invalidate_apikeys", invalidate: { apikeys: { ids: ["k1"] } } } });
    expect(key.target).toBe("API key k1");
    const runAs = auditRow({ at_ms: 5, event: "run_as_denied", entry: { "user.name": "bob", "user.run_as.name": "elastic" } });
    expect(runAs.user).toBe("bob → elastic");
  });

  it("reads what people did through roll, and names them for the filter", () => {
    const set: AuditEntry = {
      at_ms: 1,
      event: "roll_control",
      actor: "usr_ana",
      entry: { "event.action": "cluster.allowlist.set", "event.outcome": "success", "user.name": "usr_ana", "user.full_name": "ana", "origin.address": "203.0.113.7", "request.method": "PATCH", "url.path": "/v1/search/clusters/{id}", "roll.detail": { ip_allowlist: ["203.0.113.0/24"] } },
    };
    expect(auditRow(set)).toMatchObject({ failure: false, actor: "usr_ana", user: "ana", address: "203.0.113.7", action: "cluster.allowlist.set", target: "ip allowlist 203.0.113.0/24" });
    const refused: AuditEntry = {
      at_ms: 2,
      event: "ROLL_CONTROL",
      actor: "usr_ana",
      entry: { audit_category: "ROLL_CONTROL", audit_request_privilege: "cluster.console.request", audit_roll_outcome: "refused", audit_request_remote_address: "198.51.100.9", audit_roll_detail: { method: "DELETE", path: "/orders" } },
    };
    expect(auditRow(refused)).toMatchObject({ failure: true, user: "usr_ana", address: "198.51.100.9", action: "cluster.console.request (refused by the IP allowlist)", target: "DELETE /orders" });
    // The cluster's own entry of a request roll made for her, and one of roll's own work.
    const own: AuditEntry = { at_ms: 3, event: "access_denied", actor: "usr_ana", entry: { "user.name": "shop", "user.run_by.name": "usr_ana", action: "indices:data/read/search" } };
    expect(auditRow(own).user).toBe("usr_ana → shop");
    const job: AuditEntry = { at_ms: 4, event: "roll_control", actor: "roll", entry: { "event.action": "cluster.key.create", "event.outcome": "success", "user.name": "roll", "request.method": "POST", "url.path": "/v1/search/clusters/{id}/keys" } };
    expect(auditRow(job)).toMatchObject({ user: "roll (its own work)", address: null, target: "POST /v1/search/clusters/{id}/keys" });
    // Each actor once, by the name one of roll's entries gives, whichever entry came first.
    const direct: AuditEntry = { at_ms: 5, event: "authentication_failed", entry: { "user.name": "bob" } };
    expect(auditActors([own, set, refused, job, direct])).toEqual([
      { id: "usr_ana", label: "ana" },
      { id: "roll", label: "roll (its own work)" },
    ]);
  });

  it("reads OpenSearch's entries", () => {
    const anon = auditRow({ at_ms: 1, event: "FAILED_LOGIN", entry: { audit_category: "FAILED_LOGIN", audit_request_effective_user: "<NONE>", audit_rest_request_path: "/" } });
    expect(anon).toMatchObject({ failure: true, user: null, action: "/" });
    const write = auditRow({
      at_ms: 2,
      event: "COMPLIANCE_INTERNAL_CONFIG_WRITE",
      entry: { audit_category: "COMPLIANCE_INTERNAL_CONFIG_WRITE", audit_request_effective_user: "admin", audit_compliance_operation: "UPDATE", audit_trace_doc_id: "roles", audit_trace_indices: [".opendistro_security"] },
    });
    expect(write).toMatchObject({ failure: false, user: "admin", action: "UPDATE roles" });
    expect(eventLabel("access_denied")).toBe("access denied");
    expect(eventLabel("FAILED_LOGIN")).toBe("FAILED_LOGIN");
  });
});
