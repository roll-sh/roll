import { fireEvent, render, screen } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import { ContentBoundary } from "./error-page";
import { MarkStateProvider } from "./mark-state";

vi.mock("@tanstack/react-router", async (original) => ({
  ...(await original<typeof import("@tanstack/react-router")>()),
  useLocation: <T,>(opts?: { select?: (l: { pathname: string }) => T }) => {
    const l = { pathname: "/dashboard/code" };
    return opts?.select ? opts.select(l) : l;
  },
}));

it("a page that breaks shows what happened in its place, the frame stays, and Try again brings it back", () => {
  vi.spyOn(console, "error").mockImplementation(() => {});
  let broken = true;
  function Page() {
    if (broken) throw new TypeError("Cannot read properties of undefined (reading 'name')");
    return <p>Repositories</p>;
  }
  render(
    <MarkStateProvider>
      <nav>Projects</nav>
      <ContentBoundary>
        <Page />
      </ContentBoundary>
    </MarkStateProvider>,
  );

  expect(screen.getByRole("alert")).toHaveTextContent("This page didn't load");
  expect(screen.getByText("Projects")).toBeInTheDocument();
  // The error's own words are there for a bug report, folded under Details.
  expect(screen.getByText("Details").closest("details")).not.toHaveAttribute("open");
  expect(screen.getByText(/TypeError: Cannot read properties of undefined/)).toBeInTheDocument();

  broken = false;
  fireEvent.click(screen.getByRole("button", { name: "Try again" }));
  expect(screen.getByText("Repositories")).toBeInTheDocument();
  expect(screen.queryByRole("alert")).not.toBeInTheDocument();
});
