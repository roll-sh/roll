import { act, fireEvent, render, screen } from "@testing-library/react";
import type { ReactNode } from "react";
import { expect, it, vi } from "vitest";
import { api } from "@/test/api";
import type { Collaborator } from "@/lib/code-api";
import { resetOrgs } from "@/lib/org-scope";
import type { Org } from "@/lib/orgs-api";
import { ConfirmHost } from "../confirm-dialog";
import { InvitationsStrip } from "./invitations";
import { CollaboratorsPanel } from "./repo-settings";

vi.mock("@/lib/code-api", async (orig) => ({ ...(await orig()), ...(await import("@/test/api")).apiModule }));
vi.mock("@/lib/viewer", async (orig) => ({ ...(await orig()), useViewer: () => ({ status: "signed_in", handle: "bo" }) }));
vi.mock("@/components/link", () => ({ Link: ({ href, children, className }: { href: string; children: ReactNode; className?: string }) => <a href={href} className={className}>{children}</a> }));

/** Repo collaborators (docs/code/collaborators.md): its admins invite a person by name from the
 *  settings, and the invited person accepts from their inbox. */
it("invites a collaborator and accepts the invitation", async () => {
  api.collaborators.mockResolvedValue([]);
  api.inviteCollaborator.mockResolvedValue({ name: "bo", permission: "read", state: "invited" });
  render(<CollaboratorsPanel repo="ana/notes" />);
  fireEvent.change(await screen.findByRole("textbox", { name: "Username to invite" }), { target: { value: "@bo" } });
  await act(async () => void fireEvent.click(screen.getAllByRole("radio", { name: "Read" })[0]));
  await act(async () => void fireEvent.click(screen.getByRole("button", { name: "Invite" })));
  expect(api.inviteCollaborator).toHaveBeenCalledWith("ana/notes", "bo", "read");

  api.myInvitations.mockResolvedValue([{ repo: "ana/notes", permission: "read", invited_by: "ana", created_at: 0, expires_at: 1 }]);
  api.acceptInvitation.mockResolvedValue({ repo: "ana/notes", permission: "read", state: "accepted" });
  render(<InvitationsStrip />);
  expect(await screen.findByText("ana/notes")).toBeInTheDocument();
  await act(async () => void fireEvent.click(screen.getByRole("button", { name: "Accept" })));
  expect(api.acceptInvitation).toHaveBeenCalledWith("ana/notes", "bo");
  expect(screen.getByRole("link", { name: "ana/notes" })).toHaveAttribute("href", "/ana/notes");
});

/** Everybody in an organisation the admin is in (docs/code/collaborators.md, "With an organisation"), at once. */
it("shares the repository with an organisation, and stops", async () => {
  const acme: Org = { id: "org_1", name: "acme", display_name: "Acme", kind: "org", base_repo_permission: "read", base_project_role: "viewer", created_by: "usr_1", created_at: 0, role: "member", members: 3 };
  resetOrgs({ status: "ready", orgs: [acme, { ...acme, id: "org_2", name: "ana" }] });
  api.collaborators.mockResolvedValueOnce([]).mockResolvedValue([{ name: "acme", kind: "org", display_name: "Acme", permission: "write", state: "accepted", invited_by: "ana", created_at: 0, accepted_at: 0 }]);
  api.inviteCollaborator.mockResolvedValue({ name: "acme", permission: "write", state: "accepted" });
  api.removeCollaborator.mockResolvedValue(undefined);
  render(<><CollaboratorsPanel repo="ana/notes" /><ConfirmHost /></>);
  // (Never the one that owns it.)
  expect(await screen.findAllByRole("button", { name: /^Everybody in/ })).toHaveLength(1);
  await act(async () => void fireEvent.click(screen.getByRole("button", { name: "Everybody in Acme" })));
  await act(async () => void fireEvent.click(screen.getByRole("button", { name: "Share" })));
  expect(api.inviteCollaborator).toHaveBeenCalledWith("ana/notes", "acme", "write");
  expect(screen.getByRole("listitem")).toHaveTextContent("everybody in it, since");
  expect(screen.queryByRole("button", { name: "Everybody in Acme" })).toBeNull();
  await act(async () => void fireEvent.click(screen.getByRole("button", { name: "Stop sharing" })));
  await act(async () => void fireEvent.click(screen.getAllByRole("button", { name: "Stop sharing" }).at(-1)!));
  expect(api.removeCollaborator).toHaveBeenCalledWith("ana/notes", "acme");
});

/** Somebody a project let in whose role there gives nothing now (docs/members.md, "The code with an invite"): never shown as if they had access. */
it("says who has no access now, and what would bring it back", async () => {
  const lee: Collaborator = { name: "lee", display_name: null, permission: "write", state: "paused", invited_by: "ana", created_at: 0, accepted_at: 0, through: [{ project: "prj_1", name: "shop", permission: "write", paused: true }] };
  api.collaborators.mockResolvedValue([lee, { ...lee, name: "tom", display_name: "Tom Park", state: "accepted", accepted_at: Date.UTC(2001, 11, 3, 12) / 1000, through: [{ project: "prj_2", name: null, permission: "write" }] }, { ...lee, name: "kim", state: "held" as never }]);
  render(<CollaboratorsPanel repo="ana/notes" />);
  const [first, second, third] = await screen.findAllByRole("listitem");
  expect(first).toHaveTextContent("Paused: their role in shop gives nothing here");
  expect(first).not.toHaveTextContent("since");
  expect(second).toHaveTextContent("Tom Parktom · since Dec 3, 2001, through a project you can't see");
  expect(third).toHaveTextContent("Access unknown. Reload the page to check.");
  expect(third).not.toHaveTextContent("since");
});

/** Removing somebody who isn't written down yet (they accepted a project's invite this minute): said in words that stay once the list has loaded again. */
it("says when somebody to remove isn't in the list just now", async () => {
  const lee: Collaborator = { name: "lee", display_name: null, permission: "write", state: "accepted", invited_by: "ana", created_at: 0, accepted_at: 0 };
  const later = (ms: number) => new Promise((done) => setTimeout(done, ms));
  api.collaborators.mockImplementation(() => later(20).then(() => [lee]));
  api.removeCollaborator.mockRejectedValue(Object.assign(new Error("no collaborator lee"), { status: 404 }));
  render(<><CollaboratorsPanel repo="ana/notes" /><ConfirmHost /></>);
  const remove = await screen.findByRole("button", { name: "Remove" });
  await act(async () => void fireEvent.click(remove));
  await act(async () => void fireEvent.click(screen.getAllByRole("button", { name: "Remove" }).at(-1)!));
  await act(() => later(60));
  expect(screen.getByRole("alert")).toHaveTextContent("lee isn't in the list right now");
});
