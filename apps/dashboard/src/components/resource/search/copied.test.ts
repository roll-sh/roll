import { expect, it } from "vitest";
import { besideOf, bringing, comesAs, copied } from "./copied";
import { goesByIlm, goesByIsm, goesSaid, staysSaid } from "./goes";

const HELD = ["products", "help", ".ds-logs-2026.12.13-000030", ".ds-logs-2026.12.20-000031", ".ds-shop-000001", ".security-7"];
/** What the engine makes of them: each index asked for, renamed as it's told. */
const made = (picked: string[], there: string[]) =>
  bringing(HELD, picked, there, "Dec 18").map(({ body, comes, as }) => {
    const { indices, rename_pattern: p, rename_replacement: to } = body as Record<string, string>;
    const asked = indices!.split(",").flatMap((n) => (HELD.includes(n) ? [n] : HELD.filter((h) => h.startsWith(`.ds-${n}-`))));
    expect(asked.map((n) => (p ? n.replace(new RegExp(p, "g"), to!) : n))).toEqual(comes);
    return [comes, Object.fromEntries(as)];
  });

it("brings indexes of a copy back beside today's, never over them", () => {
  expect(copied(HELD)).toEqual(["logs", "shop", "help", "products"]);
  expect(made(["products"], ["reviews"])).toEqual([[["products"], { products: "products" }]]);
  expect(made(["products"], ["products"])).toEqual([[["products-dec-18"], { products: "products-dec-18" }]]);
  expect(made(["products"], ["products", "products-dec-18"])).toEqual([[["products-dec-18-2"], { products: "products-dec-18-2" }]]);
  // Only those that are there get another name.
  expect(made(["products", "help"], ["products"])).toEqual([[["help"], { help: "help" }], [["products-dec-18"], { products: "products-dec-18" }]]);
});

it("names one that comes back alone the same way", () => {
  expect(comesAs("products", [], "Dec 18")).toBe("products");
  expect(comesAs("products", ["products", "products-dec-18"], "Dec 18")).toBe("products-dec-18-2");
  expect(comesAs("logs", [".ds-logs-2026.12.24-000032", "logs-dec-18-000030"], "Dec 18")).toBe("logs-dec-18-2");
});

it("asks for a data stream's own indexes, which the engine would hide", () => {
  expect(made(["shop"], [".ds-shop-000004"])).toEqual([[["shop-dec-18"], { shop: "shop-dec-18" }]]);
  expect(made(["logs", "products"], ["products", ".ds-logs-2026.12.24-000032"])).toEqual([[["logs-dec-18-000030", "logs-dec-18-000031", "products-dec-18"], { logs: "logs-dec-18", products: "products-dec-18" }]]);
  // Under its own name it comes back as the stream it was.
  expect(made(["logs"], [])).toEqual([[[".ds-logs-2026.12.13-000030", ".ds-logs-2026.12.20-000031"], { logs: "logs" }]]);
});

it("leaves behind what would delete an old one as soon as it's back", () => {
  const [free] = bringing(HELD, ["help"], [], "Dec 18");
  expect(free!.body).toEqual({ indices: "help" });
  const [es] = bringing(HELD, ["logs"], [".ds-logs-000032"], "Dec 18");
  expect(es!.body).toMatchObject({ ignore_index_settings: ["index.lifecycle.name", "index.lifecycle.rollover_alias"], index_settings: { "index.hidden": false } });
  const [os] = bringing(HELD, ["products"], ["products"], "Dec 18", true);
  expect(os!.body).toMatchObject({ index_settings: { "index.plugins.index_state_management.auto_manage": false } });
});

it("says so only where what's here is deleted by itself", () => {
  const ilm = { logs: { policy: { phases: { hot: {}, delete: { min_age: "30d", actions: { delete: {} } } } } }, keep: { policy: { phases: { hot: {} } } } };
  expect([goesByIlm(ilm, "logs"), goesByIlm(ilm, "keep")]).toEqual(["30d", undefined]);
  const ism = (conditions: object) => ({ policy: { states: [{ name: "hot", transitions: [{ state_name: "gone", conditions }] }, { name: "gone", actions: [{ delete: {} }] }] } });
  expect([goesByIsm(ism({ min_index_age: "7d" })), goesByIsm(ism({ min_doc_count: 5 })), goesByIsm({ policy: { states: [{ name: "hot", actions: [] }] } })]).toEqual(["7d", "", undefined]);
  expect(goesSaid([{ name: "products", after: "30d" }])).toBe("It won't be deleted by itself, as products is after 30 days.");
  expect(goesSaid([{ name: "a", after: "" }])).toBe("It won't be deleted by itself, as a is.");
  expect(staysSaid(false, false, [{ name: "products", after: "30d", policy: "thirty-days" }])).toBe("It has no lifecycle policy, so nothing deletes it by itself. Today's products has thirty-days.");
  expect(besideOf(HELD, ["products", "help", "logs"], ["products", ".ds-logs-000032"])).toEqual([
    { name: "logs", stream: true },
    { name: "products", stream: false },
  ]);
});
