import { describe, expect, it } from "vitest";
import { counterpart, formatMonthly, sizeChoices, sizeRows } from "./sandbox-sizes";
import type { SandboxOffer } from "./sandboxes-api";

const price = (h: number) => ({ running: { price_usd: h }, stopped: { price_usd: 0.000986 } });
const size = (name: string, cpu: number, memory_gb: number, tier: "shared" | "vm" = "shared"): SandboxOffer => ({ name, cpu, memory_gb, disk_gb: memory_gb * 2, tier, hourly: price(0.006849) });
// roll cloud's sizes.
const SIZES = [size("standard", 2, 4), size("large", 4, 8), size("xlarge", 4, 16), size("vm", 2, 4, "vm"), size("vm-large", 4, 8, "vm")];

describe("sandbox sizes", () => {
  it("names a power once for both modes, and a dedicated size by its plain twin", () => {
    const { plain, dedicated } = sizeChoices(SIZES);
    expect(plain.map((c) => c.label)).toEqual(["Standard", "Large", "X-large"]);
    expect(dedicated.map((c) => [c.size.name, c.label])).toEqual([["vm", "Standard"], ["vm-large", "Large"]]);
  });

  it("keeps the power when dedicated turns on or off, else takes the nearest", () => {
    expect(counterpart(SIZES, SIZES[1], true)?.name).toBe("vm-large");
    expect(counterpart(SIZES, SIZES[4], false)?.name).toBe("large");
    // No dedicated X-large: the nearest is Large's.
    expect(counterpart(SIZES, SIZES[2], true)?.name).toBe("vm-large");
    expect(counterpart(SIZES.slice(0, 3), SIZES[0], true)).toBeNull();
  });

  it("lays the sizes out as one card a power, each with its dedicated twin when there is one", () => {
    expect(sizeRows(SIZES).map((r) => [r.label, r.plain?.name ?? null, r.dedicated?.name ?? null])).toEqual([
      ["Standard", "standard", "vm"],
      ["Large", "large", "vm-large"],
      ["X-large", "xlarge", null],
    ]);
    // Only dedicated sizes: each its own card.
    expect(sizeRows(SIZES.slice(3)).map((r) => [r.label, r.plain, r.dedicated?.name])).toEqual([
      ["Standard", null, "vm"],
      ["Large", null, "vm-large"],
    ]);
  });

  it("says a month running at an hour's price, to the cent", () => {
    expect([formatMonthly(0.006849), formatMonthly(0.0329), formatMonthly(0.000001)]).toEqual(["$5.00", "$24.02", "<$0.01"]);
  });
});
