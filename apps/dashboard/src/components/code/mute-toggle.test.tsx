import { fireEvent, render, screen } from "@testing-library/react";
import { beforeEach, expect, it, vi } from "vitest";
import { api, resetApi } from "@/test/api";
import { MuteToggle } from "./mute-toggle";

vi.mock("@/lib/code-api", async (orig) => ({ ...(await orig()), ...(await import("@/test/api")).apiModule }));

beforeEach(() => resetApi());

/** A pull request's Notifications (GitHub's sidebar): read, then subscribed to all of it, muted
 *  to mentions only, and back to participating, from the page itself. */
it("subscribes to, mutes and goes back on a pull request from its page", async () => {
  api.muted.mockResolvedValue({ muted: false, subscribed: false });
  api.setMuted.mockResolvedValue(null);
  api.setSubscribed.mockResolvedValue(null);
  render(<MuteToggle kind="change" id="chg_1" />);
  expect(await screen.findByRole("radio", { name: "Participating" })).toHaveAttribute("aria-checked", "true");
  fireEvent.click(screen.getByRole("radio", { name: "All activity" }));
  expect(api.setSubscribed).toHaveBeenLastCalledWith("change", "chg_1", true);
  expect(screen.getByText("Every comment here, and a pull request's landing or closing, reaches your inbox.")).toBeInTheDocument();
  fireEvent.click(screen.getByRole("radio", { name: "Mentions only" }));
  await vi.waitFor(() => expect(api.setMuted).toHaveBeenLastCalledWith("change", "chg_1", true));
  expect(screen.getByRole("radio", { name: "Mentions only" })).toHaveAttribute("aria-checked", "true");
  fireEvent.click(screen.getByRole("radio", { name: "Participating" }));
  await vi.waitFor(() => expect(api.setMuted).toHaveBeenLastCalledWith("change", "chg_1", false));
});
