import { describe, expect, it } from "vitest";
import type { BotRequest } from "./bots-api";
import { orgHandleProblem, orgOutcome, typedOrgHandle } from "./bot-org";

const card = (over: Partial<BotRequest>): BotRequest =>
  ({ id: "brq_1", org: { name: "acme", display_name: "Acme Inc." }, state: "answered", answer: { option: "create", text: null }, ...over }) as BotRequest;

describe("an org from a chat", () => {
  it("keeps a typed handle to what a handle can be, and says why one can't", () => {
    expect(typedOrgHandle("Acme Inc_2!")).toBe("acmeinc2");
    expect(orgHandleProblem("acme-inc")).toBeNull();
    expect(orgHandleProblem("acme--inc")).not.toBeNull();
    expect(orgHandleProblem("-acme")).not.toBeNull();
    expect(orgHandleProblem("")).not.toBeNull();
  });

  it("reads what the card came to", () => {
    expect(orgOutcome(card({ state: "open", answer: null }))).toBeNull();
    expect(orgOutcome(card({ answer: { option: "create", text: null, org: { name: "acme-hq", display_name: "Acme Inc." } } }))).toEqual({ made: { name: "acme-hq", display_name: "Acme Inc." } });
    expect(orgOutcome(card({ answer: { option: "create", text: null, org: { error: "acme is taken" } } }))).toEqual({ error: "acme is taken" });
    expect(orgOutcome(card({ answer: { option: "decline", text: null } }))).toEqual({ declined: true });
    expect(orgOutcome(card({ state: "expired", answer: null }))).toEqual({ expired: true });
  });
});
