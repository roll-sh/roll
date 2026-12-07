import { describe, expect, it } from "vitest";
import { request } from "@/test/bots";
import { manageOf } from "./bot-together";

describe("a bot's change that waits for the person", () => {
  const manage = (title: string) => request({ kind: "approval", title, body: "", options: [{ id: "approve", label: "Approve", primary: true }, { id: "decline", label: "Decline", primary: false }] });

  it("is told apart from a provider's approval by roll's own words, and says what will change", () => {
    expect(manageOf(manage("@lead wants to delete @ivy"))).toMatchObject({ by: "lead", target: "ivy", action: "delete" });
    expect(manageOf(manage("@lead wants @docwriter to lead goals"))).toMatchObject({ target: "docwriter", action: "lead" });
    expect(manageOf(manage("@lead wants to change what @fixer may touch"))?.change).toMatch(/repositories @fixer/);
    // A provider's own approval (it has a thread request) is never one, whatever it says.
    expect(manageOf({ ...manage("@lead wants to delete @ivy"), thread_request: "req_1" })).toBeNull();
    expect(manageOf(request({ kind: "approval", title: "Run the migrations?" }))).toBeNull();
  });
});
