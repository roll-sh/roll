import { render, screen } from "@testing-library/react";
import type { ReactNode } from "react";
import { expect, it, vi } from "vitest";

vi.mock("@/components/link", () => ({ Link: ({ href, children, className }: { href: string; children: ReactNode; className?: string }) => <a href={href} className={className}>{children}</a> }));
const { SearchResults } = await import("./search-results");

it("offers the rest of a cut-off search, up to the API's 500", () => {
  const result = { matches: [{ path: "a.ts", line: 3, text: "needle" }], files_scanned: 9, truncated: true, head: "cs_h", rev: "cs_h", overlay: null };
  render(<SearchResults repo="acme/web" result={result} query={{ q: "needle" }} more="?q=needle&more=1" />);
  expect(screen.getByRole("link", { name: "show up to 500" })).toHaveAttribute("href", "?q=needle&more=1");
});

it("never says there are no matches before every file was looked at", () => {
  const result = { matches: [], files_scanned: 9, truncated: true, next: "0:b.ts", head: "cs_h", rev: "cs_h", overlay: null };
  const { rerender } = render(<SearchResults repo="acme/web" result={result} query={{ q: "needle" }} rest="?q=needle&after=0%3Ab.ts" />);
  expect(screen.queryByText(/No matches/)).toBeNull();
  expect(screen.getByRole("link", { name: "look further" })).toHaveAttribute("href", "?q=needle&after=0%3Ab.ts");
  rerender(<SearchResults repo="acme/web" result={{ ...result, truncated: false, next: null, long_lines: 2 }} query={{ q: "needle", regex: true }} />);
  expect(screen.getByText(/No matches/)).toBeInTheDocument();
  expect(screen.getByText(/2 lines are too long/)).toBeInTheDocument();
});
