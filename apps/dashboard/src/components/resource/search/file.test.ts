import { expect, test } from "vitest";
import { beginsWith, bring, encodingOf, lookInto, notText, type Job, whyRefused } from "./file";

const bytes = (...b: number[]) => new Uint8Array(b);
/** Brings a file in and answers what was sent and how it ended. */
async function run(file: File, by: string, { most = 1e6, answer = () => ({ items: [] }) as unknown, stop = () => false } = {}) {
  const sent: string[] = [];
  let last: Job | undefined;
  await bring(await lookInto(file), "products", by, most, async (body) => (sent.push(body), answer()), (j) => (last = j), stop, async () => {});
  return { sent, job: last! };
}

test("a spreadsheet's own alphabet keeps its accents, and what isn't text is said in words", async () => {
  const old = new File([bytes(...[..."name;price\nCaf"].map((c) => c.charCodeAt(0)), 0xe9, 0x3b, 0x34, 0x0a)], "menu.csv");
  const p = await lookInto(old);
  expect([p.encoding, p.first, p.columns]).toEqual(["windows-1252", [{ name: "Café", price: 4 }], [{ name: "name", is: "text" }, { name: "price", is: "number" }]]);
  expect(encodingOf(bytes(0x61, 0xc3))).toBe("utf-8");
  expect(notText("prices.xlsx", bytes(0x50, 0x4b))).toMatch(/Save it as CSV/);
  await expect(lookInto(new File([bytes(0x1f, 0x8b, 8, 0)], "logs"))).rejects.toThrow(/Unpack it/);
});

test("documents go in pieces, and each that was refused is named by where it stands", async () => {
  const lines = [1, 2, 3].map((n) => JSON.stringify({ sku: `a${n}`, n }));
  let n = 0;
  const { sent, job } = await run(new File([[lines[0], "{broken", lines[1], lines[2]].join("\n")], "x.ndjson"), "sku", { most: 45, answer: () => ({ items: [{ index: ++n === 2 ? { status: 400, error: { type: "document_parsing_exception", reason: "no number" } } : { status: 201 } }] }) });
  expect(sent[0]).toBe('{"index":{"_id":"a1"}}\n{"sku":"a1","n":1}\n');
  expect([sent.length, job.state, job.sent, job.failed, job.refused, job.odds, job.odd[0]?.at]).toEqual([3, "done", 3, 1, [{ doc: 2, reason: "document_parsing_exception: no number" }], 1, 2]);
});

test("a cluster that's busy is asked again, and anything else ends it with its reason", async () => {
  let n = 0;
  const file = () => new File(['[{"a":1}]'], "a.json");
  const again = await run(file(), "", { answer: () => { if (++n < 3) throw new Error("es_rejected_execution_exception: full"); return { items: [] }; } });
  expect([again.sent.length, again.job.state, again.job.sent]).toEqual([3, "done", 1]);
  const ends = await run(file(), "", { answer: () => { throw new Error("security_exception: no"); } });
  expect([ends.sent.length, ends.job.state, ends.job.wrong, ends.job.sent]).toEqual([1, "stopped", "security_exception: no", 0]);
});

test("a number that has decimals further down is one from the start", async () => {
  const begins = async (name: string, text: string) => (beginsWith(await lookInto(new File([text], name)))?.mappings.dynamic_templates ?? []).flatMap(Object.keys);
  expect(await begins("a.csv", "sku,price,sold\nA1,20,3\nA2,55.5,4\n")).toEqual(["price"]);
  expect(await begins("a.json", '[{"size":{"w":2},"n":1},{"size":{"w":2.5},"n":[1,2]}]')).toEqual(["size.w"]);
  expect(await begins("a.ndjson", '{"n":1}\n{"n":2}\n')).toEqual([]);
});

test("says in words which field didn't fit", () => {
  const says = (type: string, value: string) => whyRefused(`document_parsing_exception: [1:6] failed to parse field [n] of type [${type}] in document with id 'a'. Preview of field's value: '${value}'`);
  expect(says("long", "n/a")).toBe("n holds a whole number in this index, and here it's n/a.");
  expect(says("text", "{city=Oslo}")).toBe("n holds text in this index, and has more fields inside here.");
  expect(whyRefused("version_conflict_engine_exception: [a]: it's there")).toBe("[a]: it's there");
});
