import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, expect, it, vi } from "vitest";
import { NoticeHost } from "@/components/notice-host";
import { codeApi } from "@/lib/code-api";
import { orgsApi } from "@/lib/orgs-api";
import { ApiError } from "@/lib/roll-api";
import { workspaceApi, type WorkspaceProject } from "@/lib/workspace-api";
import { Owner } from "./owner";

const acme = { id: "org_1", name: "acme", display_name: "Acme", role: "owner", base_project_role: "developer" };
vi.mock("@/lib/accounts-session", async (orig) => ({ ...(await orig<typeof import("@/lib/accounts-session")>()), useSession: () => ({ status: "signed_in", user: { id: "usr_1", handle: "maya" } }) }));
vi.mock("@/lib/org-scope", async (orig) => ({ ...(await orig<typeof import("@/lib/org-scope")>()), useOrgs: () => ({ orgs: [acme] }), setScope: vi.fn() }));
vi.mock("../team/people", async (orig) => ({ ...(await orig<typeof import("../team/people")>()), useProjectPeople: () => ({ people: [{ user: "usr_2", handle: "lee" }] }) }));
vi.mock("@/lib/workspace-store", async (orig) => ({ ...(await orig<typeof import("@/lib/workspace-store")>()), loadWorkspace: vi.fn(async () => {}) }));

const project = { id: "prj", name: "shop", owner: "usr_1", role: "owner", resources: [{ kind: "repo", ref: "maya/shop", x: 70, y: -20 }, { kind: "repo", ref: "other/lib", x: 0, y: 0 }] } as unknown as WorkspaceProject;
it("offers a move to whoever owns it, tells the project's other admins whose it is, and says a refusal in words", async () => {
  const other = { id: "org_2", name: "globex", display_name: "Globex" };
  for (const [of, says] of [
    [{ owner: "usr_2" }, "lee owns it and pays for it."],
    [{ owner: "org_2", org: other }, "Globex owns it and pays for it."],
    [{ owner: "" }, "It belongs to roll's admins."],
  ] as const) {
    const theirs = render(<Owner project={{ ...project, ...of, role: "admin" }} may />);
    expect(screen.getByText(says)).toBeTruthy();
    expect(screen.queryByRole("button")).toBeNull();
    theirs.unmount();
  }
  vi.mocked(orgsApi.transferProject).mockRejectedValueOnce(new ApiError("the project is another person's own: only they move it or what's in it", 403));
  await move();
  expect(await screen.findByText("Only whoever owns this project can move it.")).toBeTruthy();
});

const move = async () => {
  render(<><Owner project={project} may /><NoticeHost /></>);
  fireEvent.click(screen.getByRole("button", { name: "Move it to Acme…" }));
  expect(await screen.findByText(/everybody in Acme gets in as a developer/)).toBeTruthy();
  fireEvent.click(screen.getByRole("button", { name: "Move it to Acme" }));
};
beforeEach(() => {
  vi.restoreAllMocks();
  vi.spyOn(orgsApi, "transferProject").mockResolvedValue(project);
  vi.spyOn(codeApi, "transferRepo").mockResolvedValue({ full_name: "acme/shop" } as Awaited<ReturnType<typeof codeApi.transferRepo>>);
  vi.spyOn(workspaceApi, "place").mockResolvedValue({} as Awaited<ReturnType<typeof workspaceApi.place>>);
  vi.spyOn(workspaceApi, "unplace").mockResolvedValue(null as Awaited<ReturnType<typeof workspaceApi.unplace>>);
});

it("moves a project into an organisation with its own repository, whose card stays where it was", async () => {
  await move();
  await waitFor(() => expect(workspaceApi.unplace).toHaveBeenCalledWith("prj", "repo", "maya/shop"));
  expect(orgsApi.transferProject).toHaveBeenCalledWith("prj", "org_1");
  // Somebody else's isn't touched.
  expect(vi.mocked(codeApi.transferRepo).mock.calls).toEqual([["maya/shop", "acme"]]);
  expect(workspaceApi.place).toHaveBeenCalledWith("prj", "repo", "acme/shop", 70, -20);
});

it("says whether the repository moved when something after the project's move didn't work", async () => {
  vi.mocked(workspaceApi.place).mockRejectedValueOnce(new Error("no answer"));
  await move();
  expect(await screen.findByText(/maya\/shop is acme\/shop now, but its card isn't/)).toBeTruthy();
  expect(workspaceApi.unplace).not.toHaveBeenCalled();
});
