import { act, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it, vi } from "vitest";
import type { Terminal } from "@/lib/agents-api";
import { deriveGraph, foldCommands } from "@/lib/agents-graph";
import { M1, machine, mirrored } from "@/test/agents";
import { agentsHarness, renderAgents } from "@/test/agents-render";
import { CommandsRow, showCommand } from "./commands";

vi.mock("./terminal", async (orig) => ({ ...(await orig<typeof import("./terminal")>()), TerminalView: ({ terminal }: { terminal: Terminal }) => <div>screen of {terminal.id}</div> }));

const term = (id: string, over: Partial<Terminal>): Terminal => ({ id, project: null, thread: null, cwd: "/home/roll", title: "bash", status: "running", exit_code: null, cols: 80, rows: 24, created_at: 1, ...over });

it("a machine's commands are on its card, not cards of their own: the running one first, each a click from its terminal", async () => {
  const terminals = [
    term("trm_shell", { created_at: 9 }),
    term("trm_run", { title: "bash -c 'cargo test -p roll'", created_at: 2 }),
    term("trm_ok", { title: "make", status: "exited", exit_code: 0, created_at: 3 }),
    term("trm_bad", { title: "make lint", status: "exited", exit_code: 2, created_at: 4 }),
  ];
  const h = agentsHarness({ entities: terminals.map((t, i) => mirrored("terminal", t, i + 1, M1)) });
  const { graph, commands, host } = foldCommands(deriveGraph(h.client.data, { finished: true }));
  expect([...graph.nodes.values()].filter((n) => n.kind === "terminal")).toEqual([]);
  expect(graph.nodes.get(`m:${M1}`)!.children).toEqual([]);
  expect([...commands.get(`m:${M1}`)!].sort()).toEqual(terminals.map((t) => t.id).sort());
  expect(host.get("x:trm_run")).toBe(`m:${M1}`);

  const onPin = vi.fn();
  const user = userEvent.setup();
  renderAgents(<CommandsRow machine={machine()} terminals={terminals} onPin={onPin} />, h);
  const row = screen.getByRole("button", { name: /cargo test -p roll, running/ });
  await user.click(row);
  const list = await screen.findByRole("dialog");
  expect(within(list).getAllByRole("listitem").map((l) => l.textContent)).toEqual([expect.stringContaining("cargo test"), expect.stringContaining("bash"), expect.stringContaining("exit 2"), expect.stringContaining("done")]);
  await user.click(within(list).getByRole("button", { name: "Open make lint, exit 2" }));
  expect(within(list).getByText("screen of trm_bad")).toBeInTheDocument();
  await user.click(within(list).getByRole("button", { name: /^All commands on/ }));
  await user.click(within(list).getByRole("button", { name: "Clear finished" }));
  expect(h.command.mock.calls.map((c) => c[2]).filter((c) => c.type === "terminal.close")).toEqual([
    { type: "terminal.close", terminal: "trm_bad" },
    { type: "terminal.close", terminal: "trm_ok" },
  ]);
  await user.click(within(list).getByRole("button", { name: "Open make lint, exit 2" }));
  await user.click(within(list).getByRole("button", { name: "Pin to the canvas" }));
  expect(onPin).toHaveBeenCalledWith("trm_bad");
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
});

it("opens on the terminal somebody asked to see", async () => {
  const h = agentsHarness();
  renderAgents(<CommandsRow machine={machine()} terminals={[term("trm_new", { title: "claude /login" })]} />, h);
  act(() => showCommand("trm_new"));
  expect(await screen.findByText("screen of trm_new")).toBeInTheDocument();
});
