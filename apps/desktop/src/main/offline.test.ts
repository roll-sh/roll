import { expect, it } from "vitest";
import { isOfflinePage, isUnreachable, offlinePage } from "./offline.ts";

it("stands in for a page that can't load, links back to it, and escapes its address", () => {
  const page = offlinePage('https://roll.sh/dashboard?q="><script>');
  expect(isOfflinePage(page)).toBe(true);
  const html = decodeURIComponent(page.slice(page.indexOf(",") + 1));
  expect(html).toContain("roll.sh isn’t answering");
  expect(html).not.toContain("<script>");
  expect(isOfflinePage("https://roll.sh/dashboard")).toBe(false);
});

it("counts a dropped connection, not a navigation that was superseded or refused", () => {
  expect([-106, -102, -105].every(isUnreachable)).toBe(true);
  expect([0, -3, -20].some(isUnreachable)).toBe(false);
});
