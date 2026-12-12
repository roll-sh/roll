/**
 * Machines' roles (docs/code/agents.md, "Roles"): the machine sheet's editor sends role, tags and a
 * lifetime to the relay; every machine picker is grouped by role, and the Development machine is
 * where a new agent starts.
 */
import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import { machine, machineConfig, mirrored, project } from "@/test/agents";
import { agentsHarness, fakeServices, renderAgents } from "@/test/agents-render";
import { Launcher } from "./new-agent";
import { SettingsPanel } from "./settings-panel";

describe("the machine sheet's role section", () => {
  it("sends a role, a tag and a lifetime to the relay", async () => {
    const services = fakeServices();
    const m = machine({ info: { ...machine().info!, settings: machineConfig() } });
    const h = agentsHarness({ machines: [m], ctx: { services } });
    renderAgents(<SettingsPanel target="m:mch_1" onClose={vi.fn()} />, h);
    await userEvent.click(screen.getByRole("combobox", { name: "Role" }));
    await userEvent.click(await screen.findByRole("option", { name: "Development" }));
    await waitFor(() => expect(services.machines.style).toHaveBeenCalledWith("acme", "mch_1", { role: "development" }));
    await userEvent.type(screen.getByRole("textbox", { name: "Add a tag" }), "eu{Enter}");
    await waitFor(() => expect(services.machines.style).toHaveBeenCalledWith("acme", "mch_1", { tags: ["eu"] }));
    await userEvent.click(screen.getByRole("switch", { name: "Temporary" }));
    await waitFor(() => expect(services.machines.style).toHaveBeenCalledWith("acme", "mch_1", { temporary: { idle_hours: 24 } }));
  });
});

describe("machine pickers", () => {
  it("group by role, and a new agent starts on the Development machine", async () => {
    const box = machine({ id: "mch_2", name: "build-box", appearance: { role: "development" }, info: { ...machine().info!, hostname: "build-box", os: "linux" } });
    const h = agentsHarness({
      machines: [machine(), box],
      entities: [mirrored("project", project(), 1), mirrored("project", project({ id: "prj_2", name: "infra", path: "/home/roll/infra" }), 2, "mch_2")],
    });
    renderAgents(<Launcher onClose={vi.fn()} />, h);
    const dialog = screen.getByRole("dialog", { name: "New agent" });
    const picker = within(dialog).getByRole("combobox", { name: "Machine" });
    expect(picker).toHaveTextContent("build-box");
    expect(within(dialog).getByRole("combobox", { name: "Project" })).toHaveTextContent("infra");
    await userEvent.click(picker);
    const list = await screen.findByRole("listbox");
    const groups = within(list).getAllByRole("group");
    expect(groups.map((g) => g.getAttribute("aria-labelledby") && document.getElementById(g.getAttribute("aria-labelledby")!)?.textContent)).toEqual(["Development", "Other"]);
    expect(within(groups[0]).getByRole("option", { name: /build-box/ })).toBeInTheDocument();
    expect(within(groups[1]).getByRole("option", { name: /ada-mbp/ })).toBeInTheDocument();
  });
});
