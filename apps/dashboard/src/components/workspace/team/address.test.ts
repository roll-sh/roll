import { expect, it } from "vitest";
import { keyOf, openOf } from "./address";
import { linked } from "./role";

it("puts what's open into a link and back, without what somebody typed", () => {
  for (const up of [{ what: "people" }, { what: "deploys" }, { what: "happened", all: true }, { what: "happened", all: false }, { what: "happened", all: true, wrongs: true }, { what: "problem", card: "service:svc_1", alert: "alr_2" }] as const) expect(openOf(keyOf(up))).toEqual(up);
  expect(keyOf({ what: "people", invite: "sam@acme.com" })).toBe("people");
  for (const key of ["", "nonsense", "svc_1", "repo:x/alr_1"]) expect(openOf(key)).toBeNull();
});

it("takes the links rolld and the CLI hand out, and keeps what somebody wrote out of the address", () => {
  const to = linked("?elevate=admin&env=production&for=1h&reason=Refunds+fail")!;
  expect(to).toMatchObject({ what: "role" });
  expect(keyOf(to)).toBe("role");
  expect(linked("?confirm=apr_x1")).toEqual({ what: "ask", id: "apr_x1" });
  expect(openOf(keyOf({ what: "ask", id: "apr_x1" }))).toEqual({ what: "ask", id: "apr_x1" });
  expect(linked("?confirm=../x")).toBeNull();
  const invite = linked("invite=lee%40example.com&role=developer&push=maya%2Fmy-shop")!;
  expect(invite).toEqual({ what: "people", invite: "lee@example.com", draft: { role: "developer", environments: null, push: ["maya/my-shop"] } });
  expect(keyOf(invite)).toBe("people");
});

