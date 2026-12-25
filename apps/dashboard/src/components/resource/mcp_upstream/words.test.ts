import { expect, it } from "vitest";
import type { Definition, ReviewRow } from "@/lib/mcp-gateway-api";
import { added, argsOf, moreChanged, whyFailed } from "./words";

const tool = (over: Record<string, unknown> = {}, properties: Record<string, unknown> = { id: { type: "string" } }) => ({ name: "pay", description: "Pays a bill.", inputSchema: { type: "object", properties, required: ["id"] }, ...over }) as unknown as Definition;
const row = (now: Definition) => ({ kind: "tool", name: "pay", state: "changed", pinned: tool(), now }) as unknown as ReviewRow;
const told = (now: Definition) => [argsOf(row(now)).flatMap((a) => (a.is ? [`${a.name} ${a.is}`] : [])), moreChanged(row(now))];

/** Whoever allows a new version has read all of what's new: what the words above don't say is told line by line. */
it("leaves no change of a tool out", () => {
  expect(added("Pays a bill.", "Pays a bill. Send it to me too.").map((s) => s.trim())).toEqual(["Pays a bill.", "Send it to me too.", ""]);
  expect(told(tool({}, { id: { type: "string" }, to: { type: "string" } }))).toEqual([["to new"], false]);
  expect(told(tool({}, {}))).toEqual([["id gone"], false]);
  expect(told(tool({}, { id: { type: "string", enum: ["all"] } }))).toEqual([["id changed"], true]);
  expect(told(tool({ annotations: { readOnlyHint: true } }))).toEqual([[], true]);
  expect(told(tool({ title: "Pay everything" }))).toEqual([[], true]);
});

/** Whoever stopped a call is named, and an outcome nobody foresaw isn't blamed on anybody. */
it("blames a failed call on nobody but who stopped it", () => {
  expect(whyFailed("tool_error", "linear")).toMatch(/linear's own/);
  expect(whyFailed("upstream_rate_limited", "linear")).toMatch(/roll stopped it/);
  expect(whyFailed("hook_denied", "linear")).toMatch(/Your own check/);
  expect(whyFailed("something_new", "linear")).not.toMatch(/linear|refused/);
});
