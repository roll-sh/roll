import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { CiRunner, RepoRunners } from "@/lib/code-api";
import { api, resetApi } from "@/test/api";
import { repo, T0 } from "@/test/fixtures";
import { OwnerRunners, RepoRunnersSection } from "./ci-runners";

vi.mock("@/lib/code-api", async (orig) => ({ ...(await orig<typeof import("@/lib/code-api")>()), ...(await import("@/test/api")).apiModule }));

/** CI runners: registering shows the token once, in its dialog; a repo's manager enables one. */

const TOKEN = "rlci_0123456789abcdef0123456789abcdef0123456789abcdef";
const runner = (over: Partial<CiRunner> = {}): CiRunner => ({
  id: "run_1",
  name: "build-box",
  owner: "acme",
  registered_by: "ada",
  created_at: T0,
  online: false,
  last_seen_at: null,
  machine: null,
  repos: [],
  revoked: false,
  revoked_at: null,
  revoked_by: null,
  ...over,
});
const count = () => (document.body.outerHTML.match(new RegExp(TOKEN, "g")) ?? []).length;

beforeEach(() => resetApi());

describe("OwnerRunners", () => {
  it("registers a runner and shows its token once, with commands that never hold it", async () => {
    api.ciRunners.mockResolvedValue({ runners: [] });
    api.addCiRunner.mockResolvedValue({ runner: runner(), token: TOKEN });
    const u = userEvent.setup();
    render(<OwnerRunners owner="acme" />);
    await screen.findByText(/No runners yet/);

    await u.click(screen.getByRole("button", { name: /Register a runner/ }));
    await u.type(await screen.findByRole("textbox", { name: "Runner name" }), "build-box");
    api.ciRunners.mockResolvedValue({ runners: [runner()] });
    await u.click(screen.getByRole("button", { name: "Register" }));

    expect(api.addCiRunner).toHaveBeenCalledWith("acme", "build-box");
    const dialog = await screen.findByRole("dialog");
    expect(within(dialog).getByText(TOKEN).tagName).toBe("CODE");
    expect(count()).toBe(1);
    expect(within(dialog).getByText(/roll ci runner up --token-file ~\/\.config\/roll\/ci-runner\.token/)).toBeInTheDocument();
    // The list behind it (hidden from the reader while the dialog is open) has the runner, not its token.
    const list = await screen.findByRole("list", { name: "Runners", hidden: true });
    expect(within(list).getByText("build-box")).toBeInTheDocument();
    expect(list.innerHTML).not.toContain(TOKEN);

    await u.click(within(dialog).getByRole("button", { name: "I've saved it" }));
    await waitFor(() => expect(count()).toBe(0));
  });

  it("shows what the API refused in its own words", async () => {
    api.ciRunners.mockResolvedValue({ runners: [runner()] });
    api.addCiRunner.mockRejectedValue(new Error("acme already has a runner called build-box"));
    const u = userEvent.setup();
    render(<OwnerRunners owner="acme" />);
    await u.click(await screen.findByRole("button", { name: /Register a runner/ }));
    await u.type(await screen.findByRole("textbox", { name: "Runner name" }), "build-box");
    await u.click(screen.getByRole("button", { name: "Register" }));
    expect(await screen.findByText("acme already has a runner called build-box")).toBeInTheDocument();
  });
});

describe("RepoRunnersSection", () => {
  it("enables one of the owner's runners for the repo, with no secrets environment", async () => {
    const none: RepoRunners = { repo: "acme/web", fallback: false, runners: [] };
    const enabled: RepoRunners = {
      ...none,
      runners: [{ id: "run_1", name: "build-box", online: true, last_seen_at: T0, environments: [], enabled_by: "ada", enabled_at: T0 }],
    };
    api.repoCiRunners.mockResolvedValue(none);
    api.ciRunners.mockResolvedValue({ runners: [runner({ online: true, machine: { protocol: 1, version: "0.9.0", os: "linux", arch: "x86_64", slots: 2, cpus: 8, memory_mb: 16384 } })] });
    api.enableCiRunner.mockResolvedValue(enabled);
    const u = userEvent.setup();
    render(<RepoRunnersSection repo={repo()} manage />);

    await screen.findByText(/None: its checks run on roll's own runner/);
    await u.click(await screen.findByRole("button", { name: "Enable build-box" }));
    expect(api.enableCiRunner).toHaveBeenCalledWith("acme/web", "run_1", []);
    const list = await screen.findByRole("list", { name: "Enabled runners" });
    expect(within(list).getByText("build-box")).toBeInTheDocument();
    expect(within(list).getByText("online")).toBeInTheDocument();
    expect(screen.getByText(/Every runner of acme is enabled here/)).toBeInTheDocument();
  });

  it("lets a repo manager who can't list the owner's runners pick one of those the repo may enable", async () => {
    api.repoCiRunners.mockResolvedValue({ repo: "acme/web", fallback: false, runners: [] });
    api.ciRunners.mockRejectedValue(new Error("owner acme not found"));
    api.ciRunnerOptions.mockResolvedValue({ repo: "acme/web", runners: [{ id: "run_1", name: "build-box", online: false, last_seen_at: T0, enabled: false }] });
    api.enableCiRunner.mockResolvedValue({ repo: "acme/web", fallback: false, runners: [] });
    const u = userEvent.setup();
    render(<RepoRunnersSection repo={repo()} manage />);
    const choices = await screen.findByRole("list", { name: "Runners to enable" });
    expect(within(choices).getByText(/last seen/)).toBeInTheDocument();
    await u.click(within(choices).getByRole("button", { name: "Enable build-box" }));
    expect(api.enableCiRunner).toHaveBeenCalledWith("acme/web", "run_1", []);
    expect(api.ciRunnerOptions).toHaveBeenCalledWith("acme/web");
  });
});
