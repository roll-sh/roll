import { act, fireEvent, render, screen } from "@testing-library/react";
import type { ReactNode } from "react";
import { expect, it, vi } from "vitest";
import { api } from "@/test/api";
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
