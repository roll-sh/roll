import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { resetProjectDialogs } from "@/lib/agents-project-dialogs";
import { MachineNode } from "./nodes";
import { ProjectDialogs } from "./project-actions";
import { machine } from "@/test/agents";
import { agentsHarness, fakeServices, renderAgents } from "@/test/agents-render";

afterEach(() => resetProjectDialogs());

describe("a connected machine's ⋯", () => {
  it("renames it in a small dialog, and removes it from roll only after asking", async () => {
    const m = machine();
    const rename = vi.fn(async () => ({ ...m, name: "studio" }));
    const remove = vi.fn(async () => {});
    const h = agentsHarness({ machines: [m], ctx: { startNew: vi.fn(), services: fakeServices({ machines: { rename, remove } }) } });
    renderAgents(
      <>
        <MachineNode machine={m} />
        <ProjectDialogs />
      </>,
      h,
    );
    const menu = async () => {
      await userEvent.click(screen.getByRole("button", { name: "More for this machine" }));
      return screen.findByRole("menu");
    };
    expect(within(await menu()).getAllByRole("menuitem").map((i) => i.textContent)).toEqual(["New agent here", "Add a project", "Rename…", "Settings", "Remove from roll"]);
    await userEvent.click(within(screen.getByRole("menu")).getByRole("menuitem", { name: "Rename…" }));
    const dialog = await screen.findByRole("dialog", { name: "Rename ada-mbp" });
    const field = within(dialog).getByRole("textbox", { name: "Machine name" });
    await userEvent.clear(field);
    await userEvent.type(field, " studio {Enter}");
    expect(rename).toHaveBeenCalledWith("acme", m.id, "studio");
    await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());

    await userEvent.click(within(await menu()).getByRole("menuitem", { name: "Remove from roll" }));
    expect(remove).not.toHaveBeenCalled();
    await userEvent.click(within(screen.getByRole("menu")).getByRole("menuitem", { name: "Remove ada-mbp?" }));
    expect(remove).toHaveBeenCalledWith("acme", m.id);
  });
});
