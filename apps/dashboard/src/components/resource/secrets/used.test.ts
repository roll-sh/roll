import { expect, it } from "vitest";
import type { Cell } from "@/lib/secrets-api";
import { behind, type User } from "./used";

it("names the environments that still run with the value from before", () => {
  const cell = (updated_at: number) => ({ updated_at }) as Cell;
  const env = (name: string, over: Partial<User["environments"][number]> = {}): User["environments"][number] => ({ name, needs_deploy: true, active: { id: "dep_1", revision: null, created_at: 100 }, latest: { id: "dep_1", status: "active" }, ...over });
  const u: User = { id: "svc_1", name: "web", environments: [env("production"), env("staging"), env("dev", { latest: { id: "dep_2", status: "building" } }), env("qa", { needs_deploy: false }), env("new", { active: null, latest: null })] };
  // Staging needs a deploy too, but for something else.
  expect(behind(u, { cells: { production: cell(200), staging: cell(50), dev: cell(200), qa: cell(200), new: cell(200) } }).map((e) => e.name)).toEqual(["production"]);
});
