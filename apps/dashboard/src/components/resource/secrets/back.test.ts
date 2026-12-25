import { expect, it } from "vitest";
import type { ChangeDetail } from "@/lib/secrets-api";
import { backSays, backTakes, wayBack } from "./back";
import type { Secret } from "./data";

const row = (key: string, version: number, fp: string, link: unknown = null) => ({ key, path: "/", version, fp, link }) as unknown as NonNullable<ChangeDetail["state"]>[number];
const now = (key: string, version: number, fp: string, more: object = {}) => ({ id: "/" + key, key, path: "/", cells: { production: { version, fp, link: null, source: "own", ...more } } }) as unknown as Secret;
const item = (key: string, what: string[], from_fp: string | null, to_fp: string | null) => ({ key, path: "/", type: "shared" as const, what, from_fp, to_fp });

it("says what going back to before a change does to each name", () => {
  const change = {
    items: [item("CHANGED", ["changed"], "a", "b"), item("ADDED", ["added"], null, "c"), item("DELETED", ["deleted"], "d", null), item("PUT_BACK", ["changed"], "e", "f")],
    state: [row("CHANGED", 2, "b"), row("ADDED", 1, "c"), row("PUT_BACK", 2, "f"), row("UNTOUCHED", 1, "g"), row("LATER", 1, "h"), row("GONE_SINCE", 1, "i"), row("HIDDEN", 1, ""), row("LOGIN", 1, "j", { mode: "managed", ref: "db" }), row("UNLINKED", 1, "k", { mode: "live", ref: "db" })],
  };
  const secrets = [now("CHANGED", 2, "b"), now("ADDED", 1, "c"), now("PUT_BACK", 3, "e"), now("UNTOUCHED", 1, "g"), now("LATER", 4, "x"), now("NEW_SINCE", 1, "y"), now("HIDDEN", 2, ""), now("LOGIN", 5, "z", { link: { mode: "managed", ref: "db" } }), now("UNLINKED", 2, "l"), now("TAKEN_IN", 1, "t", { source: "import" })];
  const does = wayBack(change, "production", secrets);
  expect(does).toEqual({ older: ["CHANGED", "LATER", "HIDDEN", "UNLINKED"], back: ["GONE_SINCE", "DELETED"], gone: ["ADDED", "NEW_SINCE"], linked: ["UNLINKED"] });
  expect(backSays(does)).toBe("CHANGED, LATER, HIDDEN and UNLINKED get their older values. GONE_SINCE and DELETED come back. ADDED and NEW_SINCE are deleted.");
  expect(backTakes(does)).toBe("deletes ADDED and NEW_SINCE and links UNLINKED again");
  expect(backTakes({ gone: [], linked: [] })).toBe("");
});
