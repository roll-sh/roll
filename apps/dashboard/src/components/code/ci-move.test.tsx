import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, it, vi } from "vitest";
import type { RepoActions } from "@/lib/code-api";
import { api, resetApi } from "@/test/api";
import { MoveActions, offersMove, useRepoActions } from "./ci-move";

vi.mock("@/lib/code-api", async (orig) => ({ ...(await orig<typeof import("@/lib/code-api")>()), ...(await import("@/test/api")).apiModule }));
const viewer = { status: "signed_in" };
vi.mock("@/lib/viewer", () => ({ useViewer: () => viewer, canChange: () => true }));

const state = (more: Partial<RepoActions> = {}): RepoActions => ({
  repo: "acme/web",
  base: "cs_9",
  account: "acme",
  on: false,
  needs: null,
  needs_because: null,
  approve_url: null,
  moves: [{ workflow: ".github/workflows/ci.yml", job: "test", line: 4, from: "ubuntu-latest", to: "roll", vcpus: 2, memory_gb: 8, nanos_per_minute: 1_200_000, tried: true }],
  stays: [{ workflow: ".github/workflows/ci.yml", job: "mac", why: "it runs on macos-15, and roll's machines run Linux" }],
  here: 0,
  change: null,
  ...more,
});

function Page() {
  const [s, setS] = useRepoActions("acme/web", true);
  return s && offersMove(s) ? <MoveActions repo="acme/web" state={s} onChange={setS} /> : <p>nothing to move</p>;
}

beforeEach(() => resetApi());

it("says what GitHub has to approve, then moves the jobs with one button", async () => {
  api.repoActions.mockResolvedValue(state({ needs: "permission", needs_because: "roll's GitHub App needs Workflows on acme", approve_url: "https://github.com/organizations/acme/settings/installations/7" }));
  render(<Page />);
  expect((await screen.findByRole("link", { name: /Approve on GitHub/ })).getAttribute("href")).toContain("/installations/7");
  expect(screen.queryByRole("button", { name: /Open the pull request/ })).toBeNull();

  // Approved in GitHub's tab: the page knows once it's looked at again.
  api.repoActions.mockResolvedValue(state());
  window.dispatchEvent(new Event("focus"));
  api.moveActions.mockResolvedValue(state({ on: true, change: { number: 12, github_url: "https://github.com/acme/web/pull/50" } }));
  await userEvent.click(await screen.findByRole("button", { name: /Open the pull request/ }));
  expect(api.moveActions).toHaveBeenCalledWith("acme/web");
  expect((await screen.findByRole("link", { name: /Watch it on GitHub/ })).getAttribute("href")).toBe("https://github.com/acme/web/pull/50");
});

it("offers nothing where GitHub's own machines are free", async () => {
  api.repoActions.mockResolvedValue(state({ needs: "public", needs_because: "GitHub runs them for free" }));
  render(<Page />);
  await waitFor(() => expect(api.repoActions).toHaveBeenCalled());
  expect(screen.getByText("nothing to move")).toBeInTheDocument();
});
