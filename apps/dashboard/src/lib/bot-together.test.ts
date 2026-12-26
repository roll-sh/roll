import { describe, expect, it } from "vitest";
import { request } from "@/test/bots";
import type { ManageRequest } from "./bots-api";
import { manageOf, manageOutcome } from "./bot-together";

describe("a bot's change that waits for the person", () => {
  const manage = (m: ManageRequest, title = "") => request({ kind: "approval", title, body: "", manage: m, options: [{ id: "approve", label: "Approve", primary: true }, { id: "decline", label: "Decline", primary: false }] });

  it("is told apart from a provider's approval by its manage field, and says what will change", () => {
    expect(manageOf(manage({ action: "delete", bot: "ivy", by: "lead", lead: null }))).toMatchObject({ by: "lead", target: "ivy", action: "delete" });
    expect(manageOf(manage({ action: "can_lead", bot: "docwriter", by: "lead", lead: true }))).toMatchObject({ target: "docwriter", action: "lead" });
    expect(manageOf(manage({ action: "can_lead", bot: "docwriter", by: "lead", lead: false }))).toMatchObject({ action: "unlead" });
    expect(manageOf(manage({ action: "access", bot: "fixer", by: "lead", lead: null }))?.change).toMatch(/repositories @fixer/);
    // Answered, it leaves a line saying what became of it.
    const del = manage({ action: "delete", bot: "ivy", by: "lead", lead: null });
    expect(manageOutcome({ ...del, state: "answered", answer: { option: "approve", text: null } })).toBe("Approved: @ivy was deleted.");
    expect(manageOutcome({ ...del, state: "answered", answer: { option: "decline", text: null } })).toBe("Declined: @ivy stays.");
    expect(manageOutcome(del)).toBeNull();
    // Any other change is the server's own words, never a guess: a deploy approved in advance isn't leading.
    for (const action of ["routine.standing", "routine.confirm", "a.later_one"]) {
      const r = manage({ action, bot: "rev", by: "rev", lead: null }, "@rev asks you to approve in advance: deploy web to staging");
      expect(manageOf(r)).toMatchObject({ action: "other", title: r.title, change: null });
      expect(manageOutcome({ ...r, state: "answered", answer: { option: "approve", text: null } })).toBe(`Approved: ${r.title}`);
      expect(manageOutcome({ ...r, state: "answered", answer: { option: "decline", text: null } })).toBe(`Declined: ${r.title}`);
    }
    // A yes roll couldn't carry out never reads as done.
    const failed = manage({ action: "routine.confirm", bot: "rev", by: "rev", lead: null, error: "It changed since you were asked. Read it again." }, "Confirm it");
    expect(manageOutcome({ ...failed, state: "answered", answer: { option: "approve", text: null } })).toBe("Not done: Confirm it. It changed since you were asked. Read it again.");
    // An approval with roll's words but no manage field (a provider's own) is never one.
    expect(manageOf(request({ kind: "approval", title: "@lead wants to delete @ivy" }))).toBeNull();
  });
});
