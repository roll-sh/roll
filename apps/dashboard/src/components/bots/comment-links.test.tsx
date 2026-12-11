import { render, screen } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { comment } from "@/test/bots";

vi.mock("@/lib/bots-api", async (orig) => ({ ...(await orig()), viewerBots: { mentionable: vi.fn().mockResolvedValue([]) } }));
const { ConversationView } = await import("./comments");

afterEach(() => window.history.replaceState(null, "", "/"));

/** A comment's time is its link (GitHub's), and a page opened on that link (the inbox's) scrolls to
 *  the comment and marks it once the conversation is in. */
it("links each comment and lands on the one the address names", () => {
  const scroll = vi.fn();
  Element.prototype.scrollIntoView = scroll;
  window.history.replaceState(null, "", "/acme/web/changes/1#cmt_2");
  const conv = {
    state: { status: "ready" as const, comments: [comment({ id: "cmt_1", created_at: 100 }), comment({ id: "cmt_2", created_at: 200, body: "second" })], sessions: [] },
    mine: [],
    post: vi.fn(),
    drop: vi.fn(),
    refresh: vi.fn(),
  };
  const { container } = render(<ConversationView conv={conv as never} subject={{ kind: "change", id: "chg_1", repo: "acme/web" }} viewer={{ handle: null, writer: false }} signedIn={false} org={false} />);
  const second = container.querySelector("#cmt_2")!;
  expect(scroll).toHaveBeenCalledTimes(1);
  expect(scroll.mock.contexts[0]).toBe(second);
  const marked = (el: Element) => el.className.split(/\s+/).includes("border-accent/60");
  expect(marked(second)).toBe(true);
  expect(marked(container.querySelector("#cmt_1")!)).toBe(false);
  expect(screen.getAllByRole("link").filter((a) => a.getAttribute("href")?.startsWith("#")).map((a) => a.getAttribute("href"))).toEqual(["#cmt_1", "#cmt_2"]);
});
