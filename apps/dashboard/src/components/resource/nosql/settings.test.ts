import { expect, test } from "vitest";
import type { NosqlSchema } from "@/lib/nosql-api";
import { hideable, masksFor, settingOf } from "./settings";

test("a column is only offered masks that fit it, and keeps one that isn't known", () => {
  expect(masksFor("text", "mask_inner(1,1)")).toMatchObject({ value: "mask_inner(1, 1)" });
  expect(masksFor("int", "DEFAULT").options.map(([v]) => v)).toEqual(["mask_default()", "mask_null()"]);
  expect(masksFor("text", "mask_outer(2, 2)").options.at(-1)).toEqual(["mask_outer(2, 2)", "mask_outer(2, 2)"]);
  // A code made from the value is a fixed value now, and nobody is offered one.
  expect(masksFor("blob", "mask_hash()")).toEqual({ value: "mask_default()", options: [["mask_default()", "A fixed value"], ["mask_null()", "Nothing"]] });
  // It doesn't fit, so it has to stay in sight.
  expect(masksFor("int", "mask_inner(1, 1)").value).toBe("mask_inner(1, 1)");
});

test("keys can't be hidden", () => {
  const columns = [["cart_id", "partition_key"], ["added_at", "clustering"], ["email", "regular"], ["shop", "static"]].map(([name, kind]) => ({ name, kind, type: "text" }));
  const schema = { keyspaces: [{ name: "shop", system: false, tables: [{ name: "carts", columns }] }, { name: "system", system: true, tables: [{ name: "local", columns }] }] } as unknown as NosqlSchema;
  expect(hideable(schema).map((c) => c.name)).toEqual(["shop.carts.email", "shop.carts.shop"]);
});

test("a setting is sent as what it is", () => {
  expect(["true", "250", "5MiB", "007x"].map(settingOf)).toEqual([true, 250, "5MiB", "007x"]);
});
