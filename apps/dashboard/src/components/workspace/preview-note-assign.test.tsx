import { fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { useState } from "react";
import { expect, it, vi } from "vitest";
import { previewsApi, type NoteAssignment } from "@/lib/previews-api";
import { type Member, workspaceApi } from "@/lib/workspace-api";
import { NoteAssign } from "./preview-note-assign";

vi.mock("@/lib/previews-api", async (orig) => {
  const real = await orig<typeof import("@/lib/previews-api")>();
  return { ...real, previewsApi: { ...real.previewsApi, assignNote: vi.fn() } };
});
vi.mock("@/lib/workspace-api", async (orig) => {
  const real = await orig<typeof import("@/lib/workspace-api")>();
  return { ...real, workspaceApi: { ...real.workspaceApi, members: vi.fn() } };
});

const member = (handle: string, role: Member["role"]): Member => ({ project: "prj_shop", user: `usr_${handle}`, handle, role, environments: null, added_by: "usr_ada", added_at: 0 });

function Thread() {
  const [value, setValue] = useState<NoteAssignment>({ assignee: null, priority: null });
  return <NoteAssign previewId="pv_1" note="rv_1" project="prj_shop" value={value} onChange={setValue} />;
}

/** A note is assigned from the project's members who can open its previews (a viewer isn't
 * offered: roll would refuse them), and given a priority; each pick is sent on its own and the
 * thread shows what roll answered. */
it("assigns a note to a member who opens previews, and sets its priority", async () => {
  vi.mocked(workspaceApi.members).mockResolvedValue([member("bob", "developer"), member("vic", "viewer")]);
  vi.mocked(previewsApi.assignNote).mockResolvedValueOnce({ assignee: "bob", priority: null }).mockResolvedValueOnce({ assignee: "bob", priority: "high" });
  render(<Thread />);
  fireEvent.pointerDown(screen.getByRole("button", { name: "Assign the note" }));
  fireEvent.click(screen.getByRole("button", { name: "Assign the note" }));
  const people = screen.getByRole("listbox", { name: "Assign the note" });
  fireEvent.click(await within(people).findByText("@bob"));
  expect(within(people).queryByText("@vic")).toBeNull();
  expect(previewsApi.assignNote).toHaveBeenLastCalledWith("pv_1", "rv_1", { assignee: "bob" });
  await waitFor(() => expect(screen.getByRole("button", { name: "Assign the note" }).textContent).toBe("Assigned to @bob"));

  fireEvent.click(screen.getByRole("button", { name: "Set the note's priority" }));
  fireEvent.click(within(screen.getByRole("listbox", { name: "Set the note's priority" })).getByText("High"));
  expect(previewsApi.assignNote).toHaveBeenLastCalledWith("pv_1", "rv_1", { priority: "high" });
  await waitFor(() => expect(screen.getByRole("button", { name: "Set the note's priority" }).textContent).toBe("Priority: high"));
});
