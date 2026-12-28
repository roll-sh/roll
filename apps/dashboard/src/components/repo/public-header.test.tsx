import { render, screen } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { MarkStateProvider } from "@/components/mark-state";
import { PublicShell } from "./public-header";

const { viewer, loaded } = vi.hoisted(() => ({ viewer: { status: "anonymous" as string }, loaded: vi.fn() }));
vi.mock("@/lib/viewer", async (orig) => ({ ...(await orig<object>()), useViewer: () => viewer }));
vi.mock("./header-account", () => ({ HeaderAccount: () => <a href="/signin">Sign in</a> }));
vi.mock("../sheet/public-sheet", () => {
  loaded();
  return { PublicSheet: ({ children }: { children: React.ReactNode }) => <div data-testid="own-frame">{children}</div> };
});

const show = () =>
  render(
    <MarkStateProvider>
      <PublicShell crumb="maya">
        <p>The page</p>
      </PublicShell>
    </MarkStateProvider>,
  );

describe("a public page's frame", () => {
  beforeEach(() => loaded.mockClear());

  it("a visitor has the public header, and never loads the dashboard's", () => {
    viewer.status = "anonymous";
    show();
    expect(screen.getByRole("link", { name: "Sign in" })).toBeInTheDocument();
    expect(loaded).not.toHaveBeenCalled();
  });

  it("someone signed in has their own frame around the same page", async () => {
    viewer.status = "signed_in";
    show();
    expect(await screen.findByTestId("own-frame")).toHaveTextContent("The page");
    expect(screen.queryByRole("link", { name: "Sign in" })).toBeNull();
  });
});
