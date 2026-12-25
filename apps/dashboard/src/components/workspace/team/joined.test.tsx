import { render, screen } from "@testing-library/react";
import { beforeEach, expect, it, vi } from "vitest";
import type { WorkspaceProject } from "@/lib/workspace-api";
import { Joined } from "./joined";

const heard = vi.hoisted(() => ({ me: "usr_lee" }));
vi.mock("./role", () => ({ useMyId: () => heard.me }));
vi.mock("@/lib/roll-api", async (orig) => {
  const read = async (path: string) => (path.endsWith("/members") ? [
    { user: "usr_maya", handle: "maya", role: "owner", environments: null, added_by: "usr_maya", added_at: Date.now() },
    { user: "usr_iris", handle: "iris", role: "admin", environments: null, added_by: "usr_maya", added_at: Date.now() },
    { user: "usr_lee", handle: "lee", role: "viewer", environments: null, added_by: "usr_maya", added_at: Date.now() },
    { user: "usr_tom", handle: "tom", role: "viewer", environments: null, added_by: "usr_gone", added_at: Date.now() },
  ] : []);
  return { ...(await orig<object>()), callQuiet: read, call: (_: string, path: string) => read(path) };
});
const loyalty = { id: "prj_loyalty", name: "loyalty", description: "", icon: null, created_at: 1, resources: [] } as WorkspaceProject;
beforeEach(() => void (heard.me = "usr_lee"));

/** The invite page never says who invited somebody, as anybody with the link would see it. Inside, they're told. */
it("tells somebody who just joined who invited them, and nobody else", async () => {
  const { unmount } = render(<Joined project={loyalty} adds={false}>Nothing here yet</Joined>);
  expect(await screen.findByRole("heading", { name: "maya invited you to loyalty" })).toBeInTheDocument();
  expect(await screen.findByText("iris and tom are in it too.")).toBeInTheDocument();
  expect(screen.getByText("Nothing to look at yet. maya sees you've joined.")).toBeInTheDocument();
  unmount();
  // Whoever made it, and somebody whose inviter has left.
  for (const me of ["usr_maya", "usr_tom"]) {
    heard.me = me;
    const { unmount } = render(<Joined project={loyalty} adds={false}>Nothing here yet</Joined>);
    expect(await screen.findByText("Nothing here yet")).toBeInTheDocument();
    expect(screen.queryByRole("heading")).toBeNull();
    unmount();
  }
});
