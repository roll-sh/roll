import { describe, expect, it } from "vitest";
import { optionText, optionValue, pipelineFromJson, pipelineToJson, PROCESSOR_FORMS } from "@/lib/search-pipelines";
import type { SearchIndex } from "@/lib/search-api";
import { gathered } from "./indexes";
import { bareOf, blank, callers, changes, copyOf, inBrief, inUse, missing, readAs, saidOf, saysOf, STARTS, usersOf, written } from "./pipelines";

const index = (index: string) => ({ index, status: "open", health: "green", docs: 1, size_bytes: 1 }) as SearchIndex;

describe("pipelines", () => {
  it("are run by indexes, and by a data stream as its newest index is set", () => {
    const run = (default_pipeline: string) => ({ settings: { index: { default_pipeline } } });
    const by = usersOf({ products: run("clean"), help: run("_none"), ".ds-logs-2026.12.20-000001": run("old"), ".ds-logs-2026.12.21-000002": run("web") }, gathered([index("products"), index("help"), index(".ds-logs-2026.12.20-000001"), index(".ds-logs-2026.12.21-000002")]));
    expect([...by].map(([id, u]) => [id, u.map((x) => x.of.name)])).toEqual([["web", ["logs"]], ["clean", ["products"]]]);
  });
  it("are run by other pipelines too", () => expect(callers("a", { a: {}, b: { processors: [{ pipeline: { name: "a" } }] }, c: { processors: [{ set: {} }] } })).toEqual(["b"]));
  it("say what a step still needs, in the words of its form", () => {
    expect(missing({ type: "rename", options: { field: "a" } })).toBe("Rename a field needs this: New name.");
    expect(missing({ type: "drop", options: {}, onFailure: [{ type: "fail", options: {} }] })).toBe("Refuse the document needs this: What it says.");
    for (const s of STARTS) expect(s.processors.map((p) => missing({ type: Object.keys(p)[0]!, options: Object.values(p)[0] as Record<string, unknown> })).filter(Boolean)).toEqual([]);
  });
  it("offer the steps people use first, and only those the engine has", () => expect(inUse(["bytes", "set", "dissect"])).toEqual(["dissect", "set", "bytes"]));
  it("show a document field by field, before and after", () => {
    expect(changes({ input: { a: { b: "1", c: 2 }, d: [1] }, output: { a: { b: 1 }, d: [1], e: {} } })).toEqual([
      { name: "a.b", before: "1", after: "1" },
      { name: "d", before: "[1]", after: "[1]" },
      { name: "e", before: undefined, after: "{}" },
      { name: "a.c", before: "2" },
    ]);
  });
  it("can say no to what the engine does by itself", () => {
    const keep = PROCESSOR_FORMS.set!.find((o) => o.key === "override")!;
    expect([optionValue(keep, true), optionValue(keep, false), optionText(keep, undefined), optionText(keep, false)]).toEqual([false, undefined, false, true]);
  });
  it("take a value as it's typed, and a space as a sign", () => {
    const [value, sign, to] = [PROCESSOR_FORMS.set![1]!, PROCESSOR_FORMS.split![1]!, PROCESSOR_FORMS.gsub![2]!];
    expect(["shop", "5", '"5"', '{"a":1}'].map((t) => readAs(value, t))).toEqual(["shop", 5, "5", { a: 1 }]);
    for (const v of ["shop", 5, "5", true, "true"]) expect(readAs(value, written(value, v))).toEqual(v);
    expect([readAs(sign, " "), readAs(sign, ""), readAs(to, "")]).toEqual([" ", undefined, ""]);
  });
  it("say in a line what a step does", () => {
    expect([{ type: "convert", options: { field: "n", type: "integer" } }, { type: "remove", options: { field: ["a", "b"] } }, { type: "set", options: { field: "a", value: 5 } }, { type: "drop", options: {}, if: "x" }].map(saysOf)).toEqual(["n to a whole number", "a, b", "a is 5", ""]);
  });
  it("tell whoever can only look all a step was told, also what its form has no field for", () => {
    const told = saidOf({ type: "set", options: { field: "a", copy_from: "b", override: false, media_type: "text/plain" }, if: "ctx.c", ignoreFailure: true, tag: "t1" });
    expect(told.map((s) => [s.name, s.says])).toEqual([["Field", "a"], ["The field it's copied from", "b"], ["Keep a value it already has", "Yes"], ["media_type", "text/plain"], ["Only if", "ctx.c"], ["Go on when it fails", "Yes"], ["Tag", "t1"]]);
  });
  it("say in the list what they do: what somebody wrote, or the first two steps and how many come besides", () => {
    const of = (...types: string[]) => ({ processors: types.map((t) => ({ [t]: {} })) });
    expect([of("dissect", "convert", "drop", "set", "convert"), of("set", "set", "drop"), of("drop"), { ...of("set", "drop", "geoip"), description: "Web logs" }].map(inBrief)).toEqual(["Take a text apart, change its type and 3 more", "Set a field, leave the document out and 1 more", "Leave the document out", "Web logs"]);
  });
  it("ask for the fields they begin with, not for those they make", () => {
    expect(JSON.parse(blank(pipelineFromJson({ processors: STARTS[0]!.processors })))).toEqual({ message: "" });
    expect(JSON.parse(blank(pipelineFromJson({ processors: [{ set: { field: "a", copy_from: "b" } }, { rename: { field: "a", target_field: "c" } }, { trim: { field: "d.e" } }, { set: { field: "f", copy_from: "_ingest.timestamp" } }] })))).toEqual({ b: "", d: { e: "" } });
  });
  it("are the same one whenever it was saved, and a copy of the engine's is nobody else's", () => {
    const raw = { processors: [{ drop: {} }], version: 3, _meta: { managed: true } };
    expect(bareOf({ ...raw, modified_date_millis: 5 })).toBe(bareOf(raw));
    expect(pipelineToJson(copyOf(pipelineFromJson(raw)))).toEqual({ processors: [{ drop: {} }] });
  });
});
