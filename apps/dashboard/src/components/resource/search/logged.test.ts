import { expect, it } from "vitest";
import { logged } from "./logged";

const roll = (action: string, detail: unknown, outcome = "success", contents = true) => logged({ at_ms: 1000, event: "roll_control", actor: "usr_3", entry: { "user.full_name": "lee", "event.action": action, "event.outcome": outcome, "roll.detail": detail } }, contents);

it("says what was done in words, on both products", () => {
  expect(roll("cluster.settings.set", { settings: ["idle_timeout_s", "cors"] })).toMatchObject({ who: "lee", did: "changed its settings", words: "when it falls asleep, which sites may search it" });
  expect(roll("cluster.console.request", { method: "DELETE", path: "/reviews", answered: 403 }, "refused")).toMatchObject({ did: "ran", what: "DELETE /reviews", end: "refused" });
  expect(roll("cluster.doc.put", { index: "products", doc: "7" }).what).toBe("products/7");
  // Which document it was is for who may open them.
  expect(roll("cluster.doc.put", { index: "people", doc: "ana@example.com" }, "success", false).what).toBe("people");
  expect(roll("cluster.console.request", { method: "GET", path: "/people/_doc/ana@example.com" }, "success", false).what).toBe("GET /people/_doc/…");
  const turned = { audit_category: "MISSING_PRIVILEGES", audit_request_effective_user: "importer", audit_request_privilege: "indices:data/read/search", audit_trace_indices: ["reviews"] };
  expect(logged({ at_ms: 1000, event: "MISSING_PRIVILEGES", entry: turned }, true)).toMatchObject({ who: "importer", did: "wasn't allowed to read", what: "reviews" });
});
