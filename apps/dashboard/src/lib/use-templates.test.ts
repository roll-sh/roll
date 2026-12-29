import { expect, it } from "vitest";
import { TEMPLATES } from "./templates";
import { runnable } from "./use-templates";

it("offers only the templates that run here", () => {
  const ids = (at: Parameters<typeof runnable>[0]) => runnable(at).map((t) => t.id);
  expect(ids({ disks: true, postgres: true })).toEqual(TEMPLATES.map((t) => t.id));
  expect(ids({ disks: false, postgres: true })).toEqual(["umami", "directus", "metabase", "listmonk"]);
  expect(ids({ disks: true, postgres: false })).toEqual(["n8n", "uptime-kuma", "mysql", "mongodb", "rabbitmq"]);
  expect(ids({ disks: false, postgres: false })).toEqual([]);
});
