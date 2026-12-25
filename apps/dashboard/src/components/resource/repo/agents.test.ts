import { expect, it } from "vitest";
import { applySnapshot, emptyData } from "@/lib/agents-store";
import { approval, machine, mirrored, project, thread } from "@/test/agents";
import { checkoutOf, workingOn } from "./agents";

const shop = { owner: "acme", repo: "shop" };
const here = new Set(["acme/shop"]);

it("lists who waits for an answer first, then who works, and starts one where the repository can be reached", () => {
  const at = (id: string, over: object) => mirrored("thread", thread({ id, project: "prj_on", ...over }), 1);
  const data = applySnapshot(
    emptyData(),
    {
      cursor: 1,
      machines: [machine(), machine({ id: "mch_off", online: false })],
      entities: [
        mirrored("project", project({ id: "prj_on", repo: shop, updated_at: 1 }), 1),
        mirrored("project", project({ id: "prj_off", repo: shop, updated_at: 9 }), 1, "mch_off"),
        mirrored("project", project({ id: "prj_other", repo: { owner: "acme", repo: "docs" } }), 1),
        mirrored("thread", thread({ id: "thr_gone", project: "prj_off", status: "running", updated_at: 9 }), 1, "mch_off"),
        at("thr_failed", { status: "error" }),
        at("thr_works", { status: "running" }),
        at("thr_asks", { status: "waiting" }),
        at("thr_done", { status: "idle" }),
        at("thr_docs", { status: "running", project: "prj_other" }),
        mirrored("request", approval({ thread: "thr_asks" }), 1),
      ],
    },
    new Set(),
  );
  expect(workingOn(data, here).map((r) => [r.thread.id, r.is.label])).toEqual([
    ["thr_asks", "Pending approval"],
    ["thr_works", "Working"],
    ["thr_failed", "Failed"],
    ["thr_gone", "Offline · was working"],
  ]);
  expect(checkoutOf(data, here, "main").ready?.id).toBe("prj_on");
});
