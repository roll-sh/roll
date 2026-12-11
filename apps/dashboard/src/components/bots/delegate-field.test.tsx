import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it, vi } from "vitest";

const bots = vi.hoisted(() => ({ assign: vi.fn(), delegate: vi.fn(), mentionable: vi.fn() }));
vi.mock("@/lib/bots-api", async (orig) => ({ ...(await orig()), viewerBots: bots }));
const { DelegateField } = await import("./delegate-field");

const person = (name: string) => ({ kind: "person", id: name, name, owner: null, display_name: name, role: "member", avatar: null, busy: null, hold: null });

/** An issue's writer assigns it where it's shown (Linear's and GitHub's side rail): to themselves,
 *  to someone found by name, and back to no one; a refusal says why and shows who it was. */
it("assigns an issue to me, to a person found by name, and to no one", async () => {
  bots.assign.mockResolvedValue({});
  bots.mentionable.mockImplementation(async (_repo: string, q: string) => [person("ada"), person("grace"), { ...person("helper"), kind: "bot", id: "bot_1" }].filter((p) => p.name.includes(q)));
  const onChanged = vi.fn();
  const field = (assignee: string | null) => <DelegateField work="wrk_1" repo="acme/web" assignee={assignee ? { kind: "person", id: "usr_1", name: assignee, display_name: assignee } : null} delegate={null} sessions={[]} writer={false} canAssign me="ada" onChanged={onChanged} />;
  const { rerender } = render(field(null));
  await userEvent.click(screen.getByRole("button", { name: "Assign to me" }));
  expect(bots.assign).toHaveBeenLastCalledWith("wrk_1", "ada");
  rerender(field("ada"));
  // Reassigning lists people only, never the one it's on, narrowed as typed.
  await userEvent.click(screen.getByRole("button", { name: "Reassign" }));
  await userEvent.type(screen.getByLabelText("Find a person"), "gr");
  await waitFor(() => expect(screen.getAllByRole("option").map((o) => o.textContent)).toEqual(["grace@grace"]));
  await userEvent.keyboard("{Enter}");
  expect(bots.assign).toHaveBeenLastCalledWith("wrk_1", "grace");
  rerender(field("grace"));
  bots.assign.mockRejectedValueOnce(new Error("403 only the repo's writers"));
  await userEvent.click(screen.getByRole("button", { name: "Unassign grace" }));
  expect(await screen.findByText("403 only the repo's writers")).toBeTruthy();
  expect(screen.getByRole("link", { name: "grace" })).toBeTruthy();
  expect(onChanged).toHaveBeenCalledTimes(2);
});
