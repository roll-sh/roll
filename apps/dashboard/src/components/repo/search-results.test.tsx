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
