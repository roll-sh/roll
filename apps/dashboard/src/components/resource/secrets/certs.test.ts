import { describe, expect, it } from "vitest";
import type { Finding, PublicCert } from "@/lib/secrets-api";
import { calledAfter, daysOf, devicesOf, domainWrong, foundInCert, onList, together, webLine, webWrong } from "./certs";
import { when } from "./words";

const cert: PublicCert = { id: "pcr_1", name: "web", directory_url: "https://acme-v02.api.letsencrypt.org/directory", domains: ["example.com"], dns_provider: "cloudflare", status: "issued", serial: "1", not_after: Date.now() + 9e9, renews_at: Date.now() + 5e9, renewals_asked: 0, created_at: 0, created_by: "usr_1" };

describe("a certificate for the web", () => {
  it("says when it's in trouble before when it's renewed", () => {
    expect(webLine(cert)).toMatchObject({ bad: false, last: expect.stringMatching(/^Renews /) });
    expect(webLine({ ...cert, status: "failing", renews_at: undefined })).toMatchObject({ bad: true, says: "couldn't be renewed", last: expect.stringMatching(/^Ends /) });
    expect(webLine({ ...cert, status: "failing", serial: undefined, not_after: undefined, renews_at: undefined })).toMatchObject({ says: "couldn't be made", last: "Not there yet" });
    expect(webLine({ ...cert, revocations: [{ serial: "0", reason: "keyCompromise", state: "held", asked_at: 0, asked_by: "usr_2" }] })).toMatchObject({ bad: true });
  });
  it("takes a wildcard, and an own authority only a domain of one's own", () => {
    expect(webWrong("example.com, *.example.com")).toBeUndefined();
    expect(webWrong("localhost")).toBeDefined();
    expect(domainWrong("svc.internal")).toBeUndefined();
    expect(domainWrong("internal")).toBeDefined();
    expect(calledAfter("*.example.com", "web")).toBe("example-com");
  });
});

it("reads devices one a line, and names the line that's wrong", () => {
  expect(devicesOf("identifier,label,end\n# the front desk\nC02TEST0001, iPad, 2027-06-30\n00008030-0012")).toEqual([{ identifier: "C02TEST0001", label: "iPad", expires_at: Date.UTC(2027, 5, 30) }, { identifier: "00008030-0012" }]);
  expect(devicesOf("C02TEST0001\nC02TEST0002,,soon")).toMatch(/^Line 2: soon/);
});

it("says which devices are there already, and never drops what a line leaves out", () => {
  const now = Date.UTC(2027, 0, 1), day = 86_400_000;
  const on = (identifier: string, label: string, expires_at: number | null) => ({ identifier, label, expires_at, added_at: 0, added_by: "usr_1" });
  const there = [on("A1", "iPad", now + 90 * day), on("A2", "", null), on("A3", "Till", now + 30 * day), on("A4", "Old", now - day)];
  const r = onList([{ identifier: "a1", expires_at: now + 10 * day }, { identifier: "A2", expires_at: now + day }, { identifier: "A3" }, { identifier: "A4" }, { identifier: "N1" }, { identifier: "A1", expires_at: now + 20 * day }], there, now);
  // The later line for one wins, its name stays, and an earlier or a first last day revokes.
  expect(r.changed.map((c) => [c.to, c.sooner])).toEqual([[{ identifier: "A1", label: "iPad", expires_at: now + 20 * day }, true], [{ identifier: "A2", expires_at: now + day }, true]]);
  expect(r).toMatchObject({ fresh: [{ identifier: "N1" }], same: 1, over: [{ identifier: "A4" }] });
  expect(onList([{ identifier: "A3", expires_at: now + 40 * day }], there, now).changed[0].sooner).toBe(false);
});

it("a new key's end is what was picked, and none only where that was picked", () => {
  expect([daysOf("365", ""), daysOf("90", "7"), daysOf("other", "180"), daysOf("never", "7")]).toEqual([365, 90, 180, undefined]);
});

it("keeps codes made together in one line", () => {
  expect(together([{ batch: null, n: 1 }, { batch: "b", n: 2 }, { batch: null, n: 3 }, { batch: "b", n: 4 }]).map((g) => g.map((c) => c.n))).toEqual([[1], [2, 4], [3]]);
});

it("what Health found leads to the one it's about, never to a secret of the same name", () => {
  const found = (issue: Finding["issue"], key: string, detail: string, more: Partial<Finding> = {}) => foundInCert({ issue, level: "warning", environment: "", path: "", key, detail, ...more } as Finding);
  expect(found("certificate_expiring", "db.svc.internal", "ends 2027-01-05 (serial 4be1): sign a new CSR", { path: "internal" })?.item).toBe("internal");
  const live = "12 live certificates, the last for p1.dev.internal on 2026-12-20";
  expect(found("renewal_ending", "floor-3", `EST binding ends 2027-01-05: ${live}. Nothing renews with it after that`, { path: "lab" })).toEqual({ item: "lab", says: `Ends ${when(Date.parse("2027-01-05T12:00:00"))}. 12 certificates can't renew after that` });
  expect(found("renewal_ended", "floor-3", `EST binding ended 2026-12-20: ${live}. They can't renew any more, the first runs out 2027-02-01. Enroll them again`, { path: "lab" })?.says).toBe(`Has ended. 12 certificates can't renew any more. The first ends ${when(Date.parse("2027-02-01T12:00:00"))}`);
  expect(found("revoke_failing", "web", "certificate 04de isn't revoked at the CA yet (roll keeps trying): busy")?.says).toContain("keeps trying");
  expect(found("rotation_failing", "cards", "encryption key cards's scheduled rotation failed: no")?.item).toBe("cards");
  expect(found("rotation_failing", "MODEL_KEY", "refused", { environment: "production", path: "/" })).toBeUndefined();
});
