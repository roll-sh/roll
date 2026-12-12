import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it, vi } from "vitest";
import type { GitHubApp } from "@/lib/secrets-api";
import { GitHubApps } from "./github-apps";

const KEY = "-----BEGIN RSA PRIVATE KEY-----\nMIIEow-new-key\n-----END RSA PRIVATE KEY-----";
const app: GitHubApp = { id: "gha_1", name: "deploy", app_id: 1, installation_id: 2, api_base: "https://api.github.com", repositories: ["web"], permissions: { contents: "read" }, created_at: 0, created_by: "operator" } as GitHubApp;
const api = {
  githubApps: vi.fn(async () => [app]),
  replaceGitHubAppKey: vi.fn(),
};
vi.mock("./secrets-page", () => ({ useSecrets: () => ({ api, project: { id: "prj_1", name: "shop" } }) }));

/** A leaked App key is replaced in place: one GitHub refuses keeps the old and says why, and the
 *  one it takes is sent once and never shown again. */
it("replaces a GitHub App's private key, keeping the old one when GitHub refuses", async () => {
  const { container } = render(<GitHubApps />);
  await userEvent.click(await screen.findByRole("button", { name: "Replace deploy's private key" }));
  const box = screen.getByRole("textbox", { name: "deploy's new private key" });
  await userEvent.click(box);
  await userEvent.paste(KEY);
  api.replaceGitHubAppKey.mockRejectedValueOnce(new Error("GitHub refused the key: 401"));
  await userEvent.click(screen.getByRole("button", { name: "Replace the private key" }));
  expect(await screen.findByRole("alert")).toHaveTextContent("Kept the old one: GitHub refused the key: 401");
  api.replaceGitHubAppKey.mockResolvedValueOnce(app);
  await userEvent.click(screen.getByRole("button", { name: "Replace the private key" }));
  expect(api.replaceGitHubAppKey).toHaveBeenLastCalledWith("gha_1", KEY);
  await screen.findByRole("button", { name: "Replace deploy's private key" });
  expect(container.textContent).not.toContain("MIIEow");
  expect(api.githubApps).toHaveBeenCalledTimes(2);
});
