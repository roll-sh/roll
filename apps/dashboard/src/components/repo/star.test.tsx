import { act, fireEvent, render, screen } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import type { Owner, Repo } from "@/lib/code-api";
import { StarButton } from "./star";

const { stargazers } = vi.hoisted(() => ({ stargazers: vi.fn() }));
vi.mock("@/lib/repo-data", () => ({ viewerCode: () => ({ stargazers }) }));
vi.mock("@/lib/viewer", () => ({ useViewer: () => ({ status: "signed_in" }) }));
vi.mock("@/lib/signin-href", () => ({ useSigninHref: () => "/signin" }));

const ada = { name: "ada", kind: "user", display_name: "Ada Lovelace" } as Owner;

/** A repo's star count opens who starred it (GitHub's stargazers), read when it opens. */
it("lists who starred a repo from its count", async () => {
  stargazers.mockResolvedValue({ items: [ada] });
  render(<StarButton repo={{ full_name: "rollhq/web", stars_count: 1, viewer_starred: false } as Repo} />);
  expect(screen.getByRole("button", { name: "Star" })).toHaveAttribute("aria-pressed", "false");
  await act(async () => void fireEvent.click(screen.getByRole("button", { name: "1 person starred it" })));
  expect(await screen.findByRole("link", { name: /Ada Lovelace/ })).toHaveAttribute("href", "/ada");
  expect(stargazers).toHaveBeenCalledWith("rollhq/web");
});
