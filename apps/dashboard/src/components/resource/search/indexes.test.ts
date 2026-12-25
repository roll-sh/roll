import { expect, it } from "vitest";
import type { SearchIndex } from "@/lib/search-api";
import { families, gathered, inOrder, isFamily } from "./indexes";

const index = (index: string, docs: number, size_bytes: number, health = "green") => ({ index, docs, size_bytes, health, status: "open" }) as SearchIndex;

it("holds a data stream's indexes under its one name, apart from an index called the same", () => {
  const all = gathered([index(".ds-logs-2026.12.20-000002", 5, 50), index("logs", 1, 10), index(".ds-logs-2026.12.01-000001", 7, 70, "yellow"), index(".security-7", 6, 41)]);
  expect(inOrder(all, "size").map((h) => [h.name, h.stream, h.docs, h.bytes, h.health, h.system])).toEqual([
    ["logs", true, 12, 120, "yellow", false],
    [".security-7", false, 6, 41, "green", true],
    ["logs", false, 1, 10, "green", false],
  ]);
  expect(all.find((h) => h.stream)!.parts.at(-1)!.index).toBe(".ds-logs-2026.12.20-000002");
  // OpenSearch's have no day in their name.
  expect(gathered([index(".ds-logs-app-000001", 5, 50)]).map((h) => [h.name, h.stream])).toEqual([["logs-app", true]]);
});

it("puts indexes of the day under the beginning they share once there are many, and leaves few as they are", () => {
  const days = Array.from({ length: 24 }, (_, i) => index(`orders-2026.12.${String(i + 1).padStart(2, "0")}`, 1, 10));
  const all = gathered([...days, index("products", 5, 100), index("logs-2026.12", 1, 1), index("logs-2026.11", 1, 1)]);
  const rows = families(all, "size");
  expect(rows.map((r) => (isFamily(r) ? [r.beginning, r.of.length, r.bytes] : r.name))).toEqual([["orders-", 24, 240], "products", "logs-2026.11", "logs-2026.12"]);
  expect(families(gathered(days.slice(0, 5)), "name").some(isFamily)).toBe(false);
});
