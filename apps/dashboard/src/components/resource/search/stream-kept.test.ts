import { expect, it } from "vitest";
import { inEffect, keptOf, lengthOf, OFF } from "./stream-kept";

it("shows how long a stream really keeps what's written, and whose word that is", () => {
  const on = (data_retention?: string) => ({ enabled: true, data_retention });
  // Nothing says anything: forever, and nobody else to name.
  expect(keptOf(on(), {})).toMatchObject({ value: "", lasts: undefined, says: "" });
  expect(keptOf(on(), {}).options[0]).toEqual(["", "Forever"]);
  // The cluster deletes for it.
  expect(keptOf(on(), { usual: "30d" })).toMatchObject({ value: "", lasts: "30d", says: expect.stringContaining("whole cluster") });
  expect(keptOf(on(), { longest: "7d" }).options[0]).toEqual(["", "7 days, as the cluster says"]);
  // Longer than the cluster lets any: what holds is shown, not what's written there.
  const capped = keptOf(on("365d"), { longest: "30d" });
  expect(capped).toMatchObject({ value: "365d", lasts: "30d", says: "It's set to 1 year, but this cluster keeps no stream longer than 30 days." });
  expect(capped.options.find(([v]) => v === "365d")?.[1]).toBe("30 days, the longest here");
  expect(capped.options.map(([v]) => v)).not.toContain("90d");
  // Without a lifecycle nothing is deleted, whatever the cluster has.
  expect(keptOf(undefined, { usual: "30d" })).toMatchObject({ value: OFF, lasts: undefined });
  expect(keptOf({ enabled: false, data_retention: "1d" }, {})).toMatchObject({ value: OFF, lasts: undefined });
  expect(lengthOf(inEffect("", { usual: "12h", longest: "7d" }))).toBe(12 * 3_600_000);
});
