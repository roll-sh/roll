import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, it, vi } from "vitest";
import { api, resetApi } from "@/test/api";
import { StarterChecks } from "./ci-starter";

vi.mock("@/lib/code-api", async (orig) => ({ ...(await orig<typeof import("@/lib/code-api")>()), ...(await import("@/test/api")).apiModule }));
vi.mock("@/lib/viewer", () => ({ useViewer: () => ({ status: "signed_in" }), canChange: () => true }));

beforeEach(() => resetApi());

it("opens the suggested checks as a change, at the head they were read at", async () => {
  const text = '[checks.test]\nimage = "node:22"\nrun = "npm test"\n';
  api.ciStarter.mockResolvedValue({
    repo: "acme/web",
    base: "cs_9",
    declares: false,
    checks: [{ name: "test", image: "node:22", setup: null, run: "npm test", from: "package.json" }],
    left_out: [{ what: ".github/workflows/ci.yml: e2e", why: "it needs services beside it" }],
    files: { "roll.toml": { content: text } },
  });
  api.createChange.mockResolvedValue({ number: 12 } as never);
  render(<StarterChecks repo="acme/web" />);
  await userEvent.click(await screen.findByRole("button", { name: /Open as a change/ }));
  expect(api.createChange).toHaveBeenCalledWith("acme/web", expect.objectContaining({ base: "cs_9", files: { "roll.toml": { content: text } } }));
  expect((await screen.findByRole("link", { name: /Change #12/ })).getAttribute("href")).toBe("/acme/web/changes/12");
  expect(screen.getByRole("button", { name: "Left out (1)" })).toBeTruthy();
});
