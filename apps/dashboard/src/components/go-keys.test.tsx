import { fireEvent, render, screen } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import { GoKeys } from "./go-keys";

const navigate = vi.fn();
vi.mock("@tanstack/react-router", async (original) => ({
  ...(await original<typeof import("@tanstack/react-router")>()),
  useNavigate: () => navigate,
  useLocation: <T,>(opts?: { select?: (l: { pathname: string }) => T }) => {
    const l = { pathname: "/dashboard/projects/prj_1" };
    return opts?.select ? opts.select(l) : l;
  },
}));

it("G then a letter goes there (the project's own pages too); typed in a field it doesn't; ? lists the keys", async () => {
  render(
    <>
      <input aria-label="Name" />
      <GoKeys />
    </>,
  );

  fireEvent.keyDown(window, { key: "g" });
  fireEvent.keyDown(window, { key: "s" });
  expect(navigate).toHaveBeenLastCalledWith({ href: "/dashboard/projects/prj_1?card=secrets" });

  navigate.mockClear();
  const field = screen.getByLabelText("Name");
  fireEvent.keyDown(field, { key: "g" });
  fireEvent.keyDown(field, { key: "h" });
  expect(navigate).not.toHaveBeenCalled();

  fireEvent.keyDown(window, { key: "?" });
  // The list's dialog loads on its first opening (components/lazy-dialogs.tsx).
  expect(await screen.findByRole("dialog", { name: "Keyboard shortcuts" })).toBeInTheDocument();
});
