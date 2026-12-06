import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it, vi } from "vitest";
import { previewsApi, type PreviewFlow } from "@/lib/previews-api";
import { Flows, MakeFlow } from "./preview-flows";

vi.mock("@/lib/previews-api", async (orig) => {
  const real = await orig<typeof import("@/lib/previews-api")>();
  return { ...real, previewsApi: { ...real.previewsApi, makeFlow: vi.fn(), flows: vi.fn(), flow: vi.fn(), updateFlow: vi.fn() } };
});

const SESSION = `pvs_${"a".repeat(24)}`;
const EMAIL = 'input[name="email"]';
const flow: PreviewFlow = {
  id: "pvf_1",
  name: "checkout",
  page: "/checkout",
  steps: [{ click: "#add" }, { type: [EMAIL, null] }, { press: [EMAIL, "Enter"] }, "shot"],
  recorded: [{ click: "#add" }, { type: [EMAIL, null] }, { press: [EMAIL, "Enter"] }, "shot"],
  from: { preview: "pv_1", session: SESSION },
  by: "ada",
  at: Date.now(),
  changed_by: null,
  changed_at: null,
  version: 1,
  to_give: 1,
  last_run: null,
};

/** "Make a flow from this" under a session's replay makes it on the server and says what's left
 * to give; in the settings, the flow's typed value is given and saved within its recording's
 * steps, at the version read. */
it("makes a flow from a replay, then gives its typed value", async () => {
  vi.mocked(previewsApi.makeFlow).mockResolvedValue({ flow, said: ["1 typed value to give: roll never keeps what was typed"] });
  render(<MakeFlow projectId="prj_1" from={{ preview: "pv_1", session: SESSION }} />);
  await userEvent.type(screen.getByRole("textbox", { name: "Flow name" }), "checkout");
  await userEvent.click(screen.getByRole("button", { name: "Make a flow from this" }));
  expect(previewsApi.makeFlow).toHaveBeenCalledWith("prj_1", "checkout", { preview: "pv_1", session: SESSION });
  expect(await screen.findByRole("status")).toHaveTextContent("3 steps; 1 typed value to give");

  vi.mocked(previewsApi.flows).mockResolvedValue({ flows: [flow], log: [] });
  vi.mocked(previewsApi.flow).mockResolvedValue({ flow });
  vi.mocked(previewsApi.updateFlow).mockResolvedValue({ flow: { ...flow, steps: [flow.steps[0], { type: [EMAIL, "ada@example.com"] }, flow.steps[2], "shot"], to_give: 0, version: 2 } });
  render(<Flows projectId="prj_1" />);
  await userEvent.click(await screen.findByRole("button", { name: /checkout.*1 to give/ }));
  await userEvent.type(await screen.findByRole("textbox", { name: `Value typed into ${EMAIL}` }), "ada@example.com");
  await userEvent.click(screen.getByRole("button", { name: "Save" }));
  expect(previewsApi.updateFlow).toHaveBeenCalledWith("prj_1", "pvf_1", { steps: [{ click: "#add" }, { type: [EMAIL, "ada@example.com"] }, { press: [EMAIL, "Enter"] }, "shot"], version: 1 });
  expect(await screen.findByRole("button", { name: /checkout.*3 steps/ })).not.toHaveTextContent("to give");
});

/** A flow that couldn't run on a copy of the data says so in the list, and why: what it wrote
 * stayed in the preview's own data. */
it("says when a flow ran on the preview's own data", async () => {
  const ran = { preview: "pv_1", head: "cs_abcdef1", at: Date.now(), checkpoints: [{ page: "flow:checkout.1" }] };
  vi.mocked(previewsApi.flows).mockResolvedValue({
    flows: [
      { ...flow, id: "pvf_own", name: "checkout", last_run: { ...ran, on_copy: false, own_data: "queue:jobs can't be copied" } },
      { ...flow, id: "pvf_copy", name: "signup", last_run: { ...ran, on_copy: true } },
    ],
    log: [],
  });
  render(<Flows projectId="prj_1" />);
  expect(await screen.findByRole("note")).toHaveTextContent("Ran on the preview's own data, so what it wrote stays there: queue:jobs can't be copied.");
  expect(screen.getAllByRole("note")).toHaveLength(1);
  expect(screen.getByRole("button", { name: /signup/ })).toHaveTextContent("on a copy of the data");
});
