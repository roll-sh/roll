import { render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, it, vi } from "vitest";
import type { OwnerGithub, OwnerRepoActions, RepoActions } from "@/lib/code-api";
import { api, resetApi } from "@/test/api";
import { MarkStateProvider } from "../mark-state";
import { CiSetup, type CiProject } from "./ci-setup";

vi.mock("@/lib/code-api", async (orig) => ({ ...(await orig<typeof import("@/lib/code-api")>()), ...(await import("@/test/api")).apiModule }));
const leaveFor = vi.hoisted(() => vi.fn());
vi.mock("@/lib/github-trip", async (orig) => ({ ...(await orig<typeof import("@/lib/github-trip")>()), leaveFor }));

const github = (connected: boolean): OwnerGithub => ({
  configured: true,
  connect: true,
  can_manage: true,
  can_import: true,
  connections: connected ? [{ installation_id: 7, account: "acme-inc", manage_url: "https://github.com/organizations/acme-inc/settings/installations/7" } as OwnerGithub["connections"][number]] : [],
  pending: [],
  waiting: [],
  install_url: null,
});

const web = (more: Partial<RepoActions> = {}): RepoActions => ({
  repo: "acme-inc/web",
  account: "acme-inc",
  private: true,
  on: false,
  needs: null,
  needs_because: null,
  approve_url: null,
  moves: [{ workflow: ".github/workflows/ci.yml", job: "test", line: 4, from: "ubuntu-latest", to: "roll", vcpus: 2, memory_gb: 8, nanos_per_minute: 1_200_000, tried: true }],
  stays: [{ workflow: ".github/workflows/ci.yml", job: "mac", why: "it runs on macos-15, and roll's machines run Linux" }],
  here: 0,
  pull: null,
  ...more,
});
const list = (...repos: RepoActions[]): OwnerRepoActions => ({ unavailable_because: null, accounts: [{ installation_id: 7, account: "acme-inc", organisation: true, on: false }], without: 0, more: 0, repos });

const open = (project?: CiProject) => render(<CiSetup owners={["acme"]} returnTo="/dashboard?ci" project={project} onClose={() => {}} />, { wrapper: MarkStateProvider });

beforeEach(() => {
  vi.stubGlobal("fetch", async () => Response.json({ available: true, accounts: [], repos: [] }));
  resetApi();
  leaveFor.mockReset();
});

it("starts with GitHub, and comes back to where it was asked", async () => {
  api.ownerGithub.mockResolvedValue(github(false));
  api.ownerGithubConnect.mockResolvedValue({ url: "https://github.com/login/oauth" } as Awaited<ReturnType<typeof api.ownerGithubConnect>>);
  open();
  await userEvent.click(await screen.findByRole("button", { name: "Connect GitHub" }));
  expect(api.ownerGithubConnect).toHaveBeenCalledWith("acme", "/dashboard?ci");
  expect(leaveFor).toHaveBeenCalledWith("https://github.com/login/oauth");
  expect(api.ciRepos).not.toHaveBeenCalled();
});

it("moves a repository with one button, puts its card on the project, then sends you to merge it", async () => {
  api.ownerGithub.mockResolvedValue(github(true));
  api.ciRepos.mockResolvedValue(list(web({ repo: "acme-inc/api" }), web(), web({ repo: "acme-inc/site", private: false, needs: "public", needs_because: "GitHub runs them for free" })));
  api.moveToRoll.mockResolvedValue(web({ on: true, pull: { number: 50, url: "https://github.com/acme-inc/web/pull/50" } }));
  const add = vi.fn();
  open({ repos: new Set(["acme-inc/web"]), placed: () => false, add });
  const ready = within(await screen.findByRole("region", { name: "Pick a repository" }));
  // What the project is built from comes first, and the public one isn't offered.
  const buttons = ready.getAllByRole("button", { name: "Move to roll" });
  expect(buttons).toHaveLength(2);
  await userEvent.click(buttons[0]);
  expect(api.moveToRoll).toHaveBeenCalledWith("acme", "acme-inc/web");
  expect(add).toHaveBeenCalledWith("acme-inc/web");
  expect((await screen.findByRole("link", { name: /Merge #50 on GitHub/ })).getAttribute("href")).toBe("https://github.com/acme-inc/web/pull/50");
});

it("asks for GitHub's approval once, and offers the button when it's back", async () => {
  api.ownerGithub.mockResolvedValue(github(true));
  const url = "https://github.com/organizations/acme-inc/settings/installations/7";
  api.ciRepos.mockResolvedValue(list(web({ needs: "permission", needs_because: "roll's GitHub App needs Workflows", approve_url: url })));
  open();
  expect((await screen.findByRole("link", { name: /Approve on GitHub/ })).getAttribute("href")).toBe(url);
  expect(screen.queryByRole("button", { name: "Move to roll" })).toBeNull();
  api.ciRepos.mockResolvedValue(list(web()));
  window.dispatchEvent(new Event("focus"));
  expect(await screen.findByRole("button", { name: "Move to roll" })).toBeInTheDocument();
});
