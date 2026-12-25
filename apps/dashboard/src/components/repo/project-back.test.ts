import { expect, it } from "vitest";
import { backTo } from "./project-back";

const project = (id: string, home?: "here" | "elsewhere", ref = "acme/shop-web") => ({ id, name: id, resources: [{ kind: "repo" as const, ref, x: 0, y: 0, added_at: 0, home }] });
const from = (id: string, repo = "acme/shop-web") => ({ repo, id, name: id });

it("leads a repository's pages back to the project they were opened from, else its home, and never to one without it", () => {
  const all = [project("other", "elsewhere"), project("shop", "here"), project("docs", "here", "acme/docs")];
  expect(backTo("acme/shop-web", from("other"), all)?.id).toBe("other");
  expect(backTo("Acme/Shop-Web", null, all)?.id).toBe("shop");
  // The card was taken off, or it was another repository's.
  expect(backTo("acme/shop-web", from("docs"), all)?.id).toBe("shop");
  expect(backTo("acme/api", from("shop"), all)).toBeNull();
  // Before the projects are heard: only what it was opened from.
  expect(backTo("acme/shop-web", from("other"), undefined)?.id).toBe("other");
  expect(backTo("acme/api", from("other"), undefined)).toBeNull();
});
