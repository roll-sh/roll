import { describe, expect, it } from "vitest";
import type { Machine } from "./agents-api";
import { checkTags, countdown, groupByRole, parseRole, roleDefault } from "./machine-roles";

const m = (id: string, over: Partial<Machine> = {}) => ({ id, name: id, online: true, sandbox: null, appearance: {}, created_at: 0, ...over }) as Pick<Machine, "id" | "name" | "online" | "sandbox" | "appearance" | "created_at">;

describe("machine roles", () => {
  it("reads a role as the relay does: presets by any spelling, else the words", () => {
    expect(parseRole(" Checks & Previews ")).toEqual({ role: "checks" });
    expect(parseRole("GPU box")).toEqual({ role: "GPU box" });
    expect(parseRole("a\nb")).toHaveProperty("error");
    expect(checkTags([" eu", "EU", "gpu", ""])).toEqual({ tags: ["eu", "gpu"] });
  });

  it("stands for the least busy awake machine with it, else an asleep sandbox", () => {
    const dev = { role: "development" };
    const all = [m("a", { appearance: dev }), m("b", { appearance: dev, created_at: 1 }), m("c", { appearance: dev, online: false, sandbox: { size: "s", tier: "shared", status: "stopped" } }), m("d")];
    expect(roleDefault(all, "development", (id) => (id === "a" ? 2 : 0))?.id).toBe("b");
    expect(roleDefault(all.map((x) => ({ ...x, online: false })), "development")?.id).toBe("c");
    expect(roleDefault(all, "management")).toBeNull();
  });

  it("groups pickers: presets in order, custom roles by name, then Other", () => {
    const groups = groupByRole([m("x", { appearance: { role: "zeta" } }), m("y"), m("z", { appearance: { role: "gateway" } }), m("w", { appearance: { role: "management" } })]);
    expect(groups.map((g) => g.label)).toEqual(["Management", "Gateway", "zeta", "Other"]);
    expect(groupByRole([m("y")]).map((g) => g.label)).toEqual([""]);
  });

  it("counts down quietly, and says what it waits on", () => {
    expect(countdown({ expires_at: 3 * 3_600_000 }, 0)).toBe("goes in 3 h");
    expect(countdown({ expires_at: 600_000 }, 0)).toBe("goes in 10 min");
    expect(countdown({ expires_at: 0, waiting: "it hosts the model gateway" }, 5)).toBe("waiting: it hosts the model gateway");
  });
});
