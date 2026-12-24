import { act, screen } from "@testing-library/react";
import { expect, it } from "vitest";
import { USAGE_FEATURE } from "@/lib/agents-api";
import { machine, provider } from "@/test/agents";
import { agentsHarness, renderAgents } from "@/test/agents-render";
import { MachineUsage } from "./machine-usage";

const GB = 1024 ** 3;
const box = (features?: string[]) => machine({ info: { hostname: "box", os: "linux", arch: "x86_64", version: "0.1.0", home: "/home/roll", providers: [provider()], settings: null, features } });

it("follows what the machine says it's using, and shows nothing for one that can't say", () => {
  const h = agentsHarness();
  const m = box([USAGE_FEATURE]);
  const { unmount } = renderAgents(<MachineUsage machine={m} />, h);
  // The room is there before the first numbers.
  expect(screen.getAllByText("–")).toHaveLength(3);
  const say = (cpu: number, disk: number) => act(() => h.client.enqueue({ type: "usage", machine: m.id, usage: { cpu, memory: { used: 2 * GB, total: 8 * GB }, disk: { used: disk * GB, total: 40 * GB } } }));
  say(43, 12);
  expect(screen.getByText("43%")).toBeInTheDocument();
  expect(screen.getByTitle("Memory: 2 of 8 GB in use")).toHaveTextContent("25%");
  say(7, 38);
  expect(screen.queryByText("43%")).toBeNull();
  expect(screen.getByText("95%")).toHaveClass("text-danger");
  unmount();
  renderAgents(<MachineUsage machine={box()} />, h);
  expect(screen.queryByRole("group", { name: "In use now" })).toBeNull();
});
