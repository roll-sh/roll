import { expect, it } from "vitest";
import type { Link, Service, Variables } from "@/lib/apps-api";
import { copyOf } from "./settings-save";

it("copies a service without what's sealed, and a reference as what it points at", () => {
  const s = { project: "prj_1", source: { kind: "image", image: "x" }, build: {}, run: { port: 3000 } } as unknown as Service;
  const cells = [
    { name: "MODE", masked: "••••", source: "service" },
    { name: "API_KEY", masked: "••••", source: "service", sealed: true },
    { name: "DATABASE_URL", masked: "••••", source: "reference", reference: "${{ db.URL }}" },
    { name: "GONE", masked: "••••", source: "service" },
  ] as Variables["vars"];
  // An opened reference answers what it points at. A copy with that in it would hold the password itself.
  const copy = copyOf(s, "shop-copy", [], { cells, values: { MODE: "prod", API_KEY: "sk_live_1", DATABASE_URL: "postgres://me:pw@db/main" } });
  expect(copy).toEqual({ project: "prj_1", name: "shop-copy", source: s.source, build: s.build, run: s.run, variables: { MODE: "prod", DATABASE_URL: "${{ db.URL }}" } });
  // Its links let the copy do what they let the first one do, and no more.
  const links = [
    { kind: "search", ref: "srch_1", prefix: "", vars: [], indices: ["orders"], access: "read" },
    { kind: "bucket", ref: "uploads", prefix: "", vars: [], access: "write", rotates: true },
  ] as Link[];
  expect(copyOf(s, "shop-copy", links).links).toEqual([
    { kind: "search", ref: "srch_1", prefix: "", indices: ["orders"], access: "read" },
    { kind: "bucket", ref: "uploads", prefix: "", access: "write" },
  ]);
  // Not opened, none of them goes along.
  expect(copyOf(s, "shop-copy", [])).not.toHaveProperty("variables");
});
