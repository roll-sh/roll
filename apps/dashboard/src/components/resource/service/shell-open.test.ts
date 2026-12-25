import { expect, it } from "vitest";
import type { Service } from "@/lib/apps-api";
import type { Deploy, Env } from "./data";
import { waysOf } from "./shell-open";

const service = (type: "web" | "worker" | "cron") => ({ run: { type } }) as Service;
const env = (more: Partial<Env>) => ({ name: "production", active: { id: "dep_live" }, state: "running", instances: [{ id: "ins_a", state: "running" }], crash_loop: null, ...more }) as Env;
const deploy = (id: string, more: Partial<Deploy> = {}) => ({ id, status: "inactive", image: "sha256:" + id, message: id, pruned_at: null, trigger: "push", ...more }) as Deploy;
const ids = (...of: Parameters<typeof waysOf>) => waysOf(...of).map((w) => w.id);

it("offers a shell only where one can open", () => {
  expect(ids(service("web"), env({}), [])).toEqual(["", "copy"]);
  // One that sleeps is woken for it. Only a web service is.
  expect(ids(service("web"), env({ state: "stopped", instances: [] }), [])).toEqual(["", "copy"]);
  expect(ids(service("worker"), env({ state: "stopped", instances: [] }), [])).toEqual(["copy"]);
  expect(ids(service("web"), env({ state: "crashed", instances: [] }), [])).toEqual(["copy"]);
  expect(ids(service("cron"), env({ instances: [] }), [])).toEqual(["copy"]);
  expect(ids(service("web"), env({ active: null, instances: [] }), [])).toEqual([]);
});

it("looks inside a deploy that didn't come up, for as long as what it built is kept", () => {
  const failed = deploy("dep_bad", { status: "failed" });
  expect(ids(service("web"), env({}), [failed, deploy("dep_old")])).toEqual(["", "copy", "dep_bad"]);
  expect(waysOf(service("web"), env({}), [failed]).at(-1)!.body).toEqual({ console: true, deployment: "dep_bad" });
  expect(ids(service("web"), env({}), [deploy("dep_new"), deploy("dep_old")], "dep_old")).toEqual(["", "copy", "dep_old"]);
  for (const gone of [{ image: null }, { pruned_at: 1 }]) expect(ids(service("web"), env({}), [deploy("dep_bad", { status: "failed", ...gone })])).toEqual(["", "copy"]);
});
