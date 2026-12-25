import { screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeAll, expect, it, vi } from "vitest";
import { machine, mirrored, project, thread } from "@/test/agents";
import { agentsHarness, fakeServices, renderAgents, type AgentsHarness } from "@/test/agents-render";
import { Agents } from "./agents";

let conn: { client: AgentsHarness["client"]; services: ReturnType<typeof fakeServices> };
vi.mock("@/components/agents/use-connection", () => ({ useAgentsConnection: () => conn, useDemoParam: () => false }));

const shop = project({ id: "prj_shop", name: "shop", repo: { owner: "acme", repo: "shop" } });
const page = (h: AgentsHarness, writes = true) => {
  conn = { client: h.client, services: fakeServices() };
  return renderAgents(<Agents names={["acme/shop"]} main="main" writes={writes} />, h);
};
const start = () => screen.findByRole("button", { name: "Start an agent" });

// It comes with the first click, and reading it all takes a while here.
beforeAll(() => import("./launch"), 60_000);

it("starts an agent from the repository's page, and stays there", async () => {
  const user = userEvent.setup();
  const other = project({ id: "prj_docs", name: "docs" });
  const h = agentsHarness({
    machines: [machine()],
    entities: [mirrored("project", other, 1), mirrored("project", shop, 2), mirrored("thread", thread({ project: "prj_docs", updated_at: Date.now() }), 3)],
    reply: () => ({ type: "created", id: "thr_new" }),
  });
  page(h);
  await user.click(await start());
  await user.type(await screen.findByRole("textbox", { name: "Message" }), "Round the VAT{Enter}");
  await vi.waitFor(() => expect(h.command.mock.calls.map((c) => c[2])).toMatchObject([{ type: "thread.create", project: "prj_shop", prompt: "Round the VAT", worktree: true }]));
  await vi.waitFor(() => expect(screen.queryByRole("textbox", { name: "Message" })).toBeNull());
  expect(await start()).toBeInTheDocument();
});

it("says what's missing, and offers nothing to somebody who only reads", async () => {
  const user = userEvent.setup();
  const alone = page(agentsHarness({ machines: [] }));
  await user.click(await start());
  expect(await screen.findByText("Connect a machine first")).toBeInTheDocument();
  alone.unmount();

  const nowhere = page(agentsHarness({ machines: [machine()] }));
  await user.click(await start());
  expect(await screen.findByRole("button", { name: /ada-mbp/ })).toBeInTheDocument();
  nowhere.unmount();

  page(agentsHarness({ machines: [machine()], entities: [mirrored("project", shop, 1), mirrored("thread", thread({ project: "prj_shop", status: "running" }), 2)] }), false);
  expect(await screen.findByText("Fix the flaky queue test")).toBeInTheDocument();
  expect(screen.queryByRole("button", { name: "Start an agent" })).toBeNull();
});
