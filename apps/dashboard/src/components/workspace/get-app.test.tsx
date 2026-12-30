import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { GetApp } from "./get-app";

const sessions = vi.hoisted(() => vi.fn());
vi.mock("@/lib/accounts-api", () => ({ accountsApi: { sessions } }));

const CHROME = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/140.0.0.0 Safari/537.36";
const app = (system: string) => `Mozilla/5.0 (${system}) AppleWebKit/537.36 (KHTML, like Gecko) roll/0.1.2 Chrome/140.0.0.0 Electron/38.0.0 Safari/537.36`;
const signedInWith = (...agents: string[]) => sessions.mockResolvedValue(agents.map((user_agent) => ({ user_agent })));
const offer = () => screen.queryByRole("complementary", { name: "Desktop app" });

beforeEach(() => {
  localStorage.clear();
  document.documentElement.dataset.os = "mac";
});
afterEach(() => {
  delete document.documentElement.dataset.os;
  sessions.mockReset();
});

test("Home offers the desktop app until they're signed in with it on a computer like this one, or close the offer", async () => {
  // In a browser here, and in the app on another system.
  signedInWith(CHROME, app("Windows NT 10.0; Win64; x64"));
  render(<GetApp />);
  await waitFor(() => expect(offer()).not.toBeNull());
  expect(screen.getByRole("link", { name: "Download for Mac" })).toHaveAttribute("href", "/download");
  cleanup();

  signedInWith(CHROME, app("Macintosh; Intel Mac OS X 10_15_7"));
  render(<GetApp />);
  await waitFor(() => expect(sessions).toHaveBeenCalledTimes(2));
  await Promise.resolve();
  expect(offer()).toBeNull();
  cleanup();

  signedInWith(CHROME);
  render(<GetApp />);
  await waitFor(() => expect(offer()).not.toBeNull());
  fireEvent.click(screen.getByRole("button", { name: "Don't offer the app again" }));
  expect(offer()).toBeNull();
  cleanup();
  render(<GetApp />);
  expect(offer()).toBeNull();
  expect(sessions).toHaveBeenCalledTimes(3);
});
