import { describe, expect, it } from "vitest";
import type { Rule } from "./access-api";
import { levelOf } from "./access-level";

const rule = (actions: Rule["actions"], more: Partial<Rule> = {}): Rule => ({ product: "*", resources: "*", actions, ...more });
const ASKS = rule({ read: "allow", write: "allow", delete: "ask", reveal: "ask", deploy: "ask" });
const AGENTS: Rule = { product: "agents", resources: [{ id: "maya" }], actions: { admin: "allow" } };

describe("a connection's level", () => {
  it("is one of three for what the consent screen gives", () => {
    expect(levelOf([rule({ read: "allow", write: "allow", delete: "allow", reveal: "allow", deploy: "allow", admin: "allow" })])).toEqual({ level: "full", besides: [] });
    expect(levelOf([ASKS])).toEqual({ level: "agent", besides: [] });
    expect(levelOf([rule({ read: "allow" })])).toEqual({ level: "read-only", besides: [] });
  });
  it("says a rule that was added twice once", () => {
    expect(levelOf([ASKS, AGENTS, { ...AGENTS }])).toEqual({ level: "agent", besides: [AGENTS] });
  });
  it("never calls rules less than they are", () => {
    // It may delete anywhere without asking, so it doesn't "ask first".
    expect(levelOf([rule({ read: "allow", write: "allow", delete: "allow" })]).level).toBeNull();
    // Everything, but only in development, isn't full access.
    expect(levelOf([rule({ read: "allow", write: "allow", delete: "allow", reveal: "allow", deploy: "allow", admin: "allow" }, { environments: ["development"] })]).level).toBeNull();
    expect(levelOf([AGENTS]).level).toBeNull();
  });
});
