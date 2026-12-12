import { fireEvent, render, screen } from "@testing-library/react";
import { beforeEach, expect, it, vi } from "vitest";
import { api, resetApi } from "@/test/api";
import { MuteToggle } from "./mute-toggle";

vi.mock("@/lib/code-api", async (orig) => ({ ...(await orig()), ...(await import("@/test/api")).apiModule }));

beforeEach(() => resetApi());

/** A pull request's Notifications (GitHub's sidebar): read, then muted from the page itself. */
it("mutes a pull request from its page", async () => {
  api.muted.mockResolvedValue({ muted: false });
  api.setMuted.mockResolvedValue(null);
  render(<MuteToggle kind="change" id="chg_1" />);
  fireEvent.click(await screen.findByRole("button", { name: "Mute" }));
  expect(api.setMuted).toHaveBeenCalledWith("change", "chg_1", true);
  expect(screen.getByRole("button", { name: "Unmute" })).toHaveAttribute("aria-pressed", "true");
  expect(screen.getByText("Only a mention of you reaches your inbox from here.")).toBeInTheDocument();
});
