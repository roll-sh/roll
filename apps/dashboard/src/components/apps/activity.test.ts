import { describe, expect, it } from "vitest";
import type { AppEvent } from "@/lib/apps-api";
import { auditChanges } from "./activity";

const entry = (changes: unknown): AppEvent => ({ seq: 1, at: 0, kind: "audit.settings", service: "svc_1", environment: "", deployment: null, data: { actor: "ada", changes } });

describe("an audit entry's changes", () => {
  it("shows a plain setting before and after, and a secret one by its key only", () => {
    expect(
      auditChanges(
        entry([
          { key: "run.min_instances", before: 0, after: 2 },
          { key: "branch", before: null, after: "main" },
          { key: "run.sidecars", before: [], after: [{ name: "proxy" }] },
          { key: "access.password" },
        ]),
      ),
    ).toEqual([
      { key: "run.min_instances", before: "0", after: "2" },
      { key: "branch", before: "none", after: "main" },
      { key: "run.sidecars", before: "[]", after: '[{"name":"proxy"}]' },
      { key: "access.password" },
    ]);
  });

  it("is nothing for an entry from before changes were kept", () => {
    expect(auditChanges({ ...entry(undefined), data: { changed: ["name"] } })).toEqual([]);
  });
});
