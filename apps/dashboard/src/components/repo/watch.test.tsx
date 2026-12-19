import { act, fireEvent, render, screen } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import type { Repo } from "@/lib/code-api";
import { api } from "@/test/api";
import { WatchButton } from "./watch";

vi.mock("@/lib/code-api", async (orig) => ({ ...(await orig()), ...(await import("@/test/api")).apiModule }));
vi.mock("@/lib/viewer", () => ({ useViewer: () => ({ status: "signed_in" }) }));

/** Watching a repo (GitHub's Watch): its level shows, and picking another says so to the server. */
it("watches a repo for all its activity", async () => {
  api.watching.mockResolvedValue({ level: "participating" });
  api.watch.mockResolvedValue({ level: "all" });
  render(<WatchButton repo={{ full_name: "acme/web" } as Repo} className="" />);
  const watch = await screen.findByRole("button", { name: "Watch" });
  await act(async () => void fireEvent.click(watch));
  expect(screen.getByRole("radio", { name: /Participating/ })).toHaveAttribute("aria-checked", "true");
  await act(async () => void fireEvent.click(screen.getByRole("radio", { name: /All activity/ })));
  expect(api.watch).toHaveBeenCalledWith("acme/web", "all");
  expect(screen.getByRole("button", { name: "Watching" })).toBeInTheDocument();
});
