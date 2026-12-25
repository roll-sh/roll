import { createRef, type ReactNode } from "react";
import { fireEvent, render, screen } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import type { WorkspaceProject } from "@/lib/workspace-api";
import type { Can } from "../page";
import type { Project } from "./data";
import { Overview } from "./overview";

const go = vi.hoisted(() => vi.fn());
vi.mock("../address", () => ({ usePageAddress: () => ({ asked: {}, go, link: () => "" }) }));
vi.mock("@/components/secrets/people", async (all) => ({ ...(await all<typeof import("@/components/secrets/people")>()), PeopleScope: ({ children }: { children: ReactNode }) => children, usePeople: () => ({ dir: null }) }));
vi.mock("./who", () => ({ useWho: () => () => "lee" }));
vi.mock("./approvers", async (all) => ({ ...(await all<typeof import("./approvers")>()), useWaitsFor: () => () => undefined }));
vi.mock("./list", () => ({ List: () => null }));

it("opens with an approval waiting, and leads to it", () => {
  const change = { id: "req_1", state: "open", waiting_on_you: true, author: "usr_2", yours: false, items: [{ key: "STRIPE_SECRET_KEY", path: "/", what: ["changed"] }], gates: [], reviews: [] };
  const of = {
    envs: [{ slug: "production", name: "Production" }],
    secrets: [{ id: "/STRIPE_SECRET_KEY", key: "STRIPE_SECRET_KEY", path: "/", cells: { production: { fp: "a", version: 1 } }, required: false }],
    folders: [],
    previews: [],
    health: { at: 1, value: [], again: async () => {} },
    found: [],
    bad: [],
    rest: [],
    asks: { at: 1, value: [{ id: "req_1", env: "production", by: "usr_2", yours: false, at: Date.now(), why: "", change }], again: async () => {} },
    opens: () => false,
    may: () => true,
    mine: [],
    changed: () => {},
  } as unknown as Project;
  const rights = { change: true, manage: false, contents: false };
  const can: Can = { ...rights, anywhere: rights, ask: rights, in: () => can };
  render(<Overview of={of} project={{ id: "prj_1", name: "shop", resources: [] } as unknown as WorkspaceProject} can={can} find={createRef()} />);
  screen.getByText("Approvals");
  fireEvent.click(screen.getByText("Look"));
  expect(go).toHaveBeenCalledWith({ ask: "production:req_1" });
});
