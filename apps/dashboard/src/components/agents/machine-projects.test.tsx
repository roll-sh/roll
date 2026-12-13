import { screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { agentsSurface, resetAgentsSurface } from "@/lib/agents-surface";
import { MachineNode, ProjectNode } from "./nodes";
import { machine, mirrored, project } from "@/test/agents";
import { agentsHarness, renderAgents } from "@/test/agents-render";

afterEach(() => resetAgentsSurface());

describe("a project before its first thread", () => {
  it("opens a new agent in the clicked project, or its settings if the machine can't run one", async () => {
    const cli = project({ id: "prj_cli", name: "cli" });
    const startNew = vi.fn();
    const h = agentsHarness({ entities: [mirrored("project", project(), 1), mirrored("project", cli, 2)], ctx: { startNew } });
    const { rerender } = renderAgents(
      <>
        <MachineNode machine={machine()} />
        <ProjectNode project={cli} machine={machine()} />
      </>,
      h,
    );
    await userEvent.click(screen.getByText("cli"));
    expect(startNew).toHaveBeenCalledWith(cli.id);
    rerender(<ProjectNode project={cli} machine={machine({ online: false })} />);
    await userEvent.click(screen.getByText("cli"));
    expect(agentsSurface.get().view).toEqual({ kind: "settings", target: "p:prj_cli" });
  });
});
