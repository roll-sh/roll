import { act, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, expect, it } from "vitest";
import { DISK_FEATURE, USAGE_FEATURE, type Command, type Reply } from "@/lib/agents-api";
import { resetProjectDialogs } from "@/lib/agents-project-dialogs";
import { machine, provider } from "@/test/agents";
import { agentsHarness, renderAgents } from "@/test/agents-render";
import { MachineUsage } from "./machine-usage";
import { ProjectDialogs } from "./project-actions";

afterEach(() => resetProjectDialogs());

const GB = 1024 ** 3;
const box = (features: string[]) =>
  machine({
    name: "build",
    sandbox: { size: "standard", tier: "shared", status: "running" },
    info: { hostname: "box", os: "linux", arch: "x86_64", version: "0.1.0", home: "/home/roll", providers: [provider()], settings: null, features },
  });

it("says a sandbox's disk is filling up, and frees what's picked", async () => {
  const m = box([USAGE_FEATURE, DISK_FEATURE]);
  const reply = (c: Command): Reply =>
    c.type === "disk.look"
      ? {
          type: "disk_found",
          items: [
            { path: "/home/roll/app/target", kind: "build", bytes: 12 * GB },
            { path: "/home/roll/web/target", kind: "build", bytes: 6 * GB, in_use: true },
            { path: "/home/roll/app/node_modules", kind: "packages", bytes: 2 * GB },
          ],
        }
      : { type: "disk_cleared", freed: 14 * GB };
  const h = agentsHarness({ machines: [m], reply });
  renderAgents(
    <>
      <MachineUsage machine={m} />
      <ProjectDialogs />
    </>,
    h,
  );
  const say = (disk: number) => act(() => h.client.enqueue({ type: "usage", machine: m.id, usage: { cpu: 5, disk: { used: disk * GB, total: 32 * GB } } }));
  say(20);
  expect(screen.queryByText(/left/)).toBeNull();
  say(27);
  expect(screen.getByText("Disk filling up, 5 GB left")).toBeInTheDocument();
  say(30);
  expect(screen.getByText("Disk almost full, 2 GB left")).toHaveClass("text-danger");

  await userEvent.click(screen.getByRole("button", { name: "Free up space" }));
  const dialog = await screen.findByRole("dialog", { name: "Free up space on build" });
  // What a project needs to run isn't picked, and what's in use can't be.
  expect(await within(dialog).findByRole("checkbox", { name: "Build files, ~/app/target" })).toBeChecked();
  expect(within(dialog).getByRole("checkbox", { name: "Build files, ~/web/target" })).toBeDisabled();
  const packages = within(dialog).getByRole("checkbox", { name: "Installed packages, ~/app/node_modules" });
  expect(packages).not.toBeChecked();
  expect(within(dialog).getByRole("button", { name: "Free 12 GB" })).toBeEnabled();
  await userEvent.click(packages);
  await userEvent.click(within(dialog).getByRole("button", { name: "Free 14 GB" }));
  await waitFor(() => expect(h.command).toHaveBeenLastCalledWith(m.id, expect.any(String), { type: "disk.clear", paths: ["/home/roll/app/target", "/home/roll/app/node_modules"] }));
  expect(await screen.findByRole("dialog", { name: "14 GB freed" })).toBeInTheDocument();
});

it("offers nothing on a sandbox whose daemon is older", () => {
  const m = box([USAGE_FEATURE]);
  const h = agentsHarness({ machines: [m] });
  renderAgents(<MachineUsage machine={m} />, h);
  act(() => h.client.enqueue({ type: "usage", machine: m.id, usage: { cpu: 5, disk: { used: 31 * GB, total: 32 * GB } } }));
  expect(screen.getByText("Disk almost full, 1 GB left")).toBeInTheDocument();
  expect(screen.queryByRole("button", { name: "Free up space" })).toBeNull();
});
