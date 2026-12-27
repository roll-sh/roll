import { fireEvent, render, screen } from "@testing-library/react";
import { Code, GitPullRequest } from "lucide-react";
import { expect, it, vi } from "vitest";
import { Places, type Inside } from "./side-places";
import { Slide } from "./side-slide";

it("shows an opened thing's places and the way back in place of everywhere else, and gives that back when it's closed", () => {
  const back = vi.fn();
  const visit = vi.fn();
  const inside: Inside = {
    label: "Repository",
    back: { name: "shop", href: "/dashboard/projects/prj_shop", go: back },
    groups: [
      [
        { id: "overview", name: "Code", icon: Code, href: "/x", here: true, go: () => {} },
        { id: "changes", name: "Pull requests", icon: GitPullRequest, href: "/acme/shop/changes", count: 7, go: visit },
      ],
    ],
  };
  const root = <a href="/dashboard">Home</a>;
  const { rerender } = render(<Slide inside={null}>{root}</Slide>);
  expect(screen.getByText("Home").closest("[inert]")).toBeNull();

  rerender(<Slide inside={<Places {...inside} />}>{root}</Slide>);
  expect(screen.getByText("Home").closest("[inert]")).not.toBeNull();
  expect(screen.getByRole("link", { name: "Code" })).toHaveAttribute("aria-current", "page");
  fireEvent.click(screen.getByRole("link", { name: /Pull requests/ }));
  expect(visit).toHaveBeenCalledOnce();
  fireEvent.click(screen.getByRole("link", { name: "Back to shop" }));
  expect(back).toHaveBeenCalledOnce();

  rerender(<Slide inside={null}>{root}</Slide>);
  expect(screen.getByText("Home").closest("[inert]")).toBeNull();
  // It's still drawn while it slides away, and nobody can press it.
  expect(screen.getByText("Pull requests").closest("[inert]")).not.toBeNull();
});
