import { beforeEach, expect, it } from "vitest";
import { cameBack, openedIn, projectOf, wentPublic } from "./repo-in-project";
import { leftProject, openedFrom } from "./repo-in-project-keep";
import { HINT_COOKIE } from "./signed-in-hint";

const shop = { repo: "acme/shop", card: "acme/shop", id: "prj_shop", name: "shop" };

beforeEach(() => {
  document.cookie = `${HINT_COOKIE}=1; Path=/`;
  leftProject(shop.repo);
});

it("keeps a repository's own pages in the project it was opened from, until the project is gone", () => {
  expect(projectOf("acme/shop", "/acme/shop/changes")).toBeNull();
  openedFrom(shop);
  expect(projectOf("acme/shop", "/acme/shop/changes/7")).toEqual(shop);
  expect(projectOf("Acme/Shop", "/Acme/Shop/changes")).toEqual(shop);
  // Another repository, and its public front page, are everybody's.
  expect(projectOf("acme/docs", "/acme/docs/changes")).toBeNull();
  expect(projectOf("acme/shop", "/acme/shop")).toBeNull();
  leftProject("acme/shop");
  expect(projectOf("acme/shop", "/acme/shop/changes")).toBeNull();
});

it("goes back into the project from its public page, and stays public while somebody looks around there", () => {
  openedFrom(shop);
  // The pull requests at step 2, its public page at 3, and its issues from there at 4.
  wentPublic("acme/shop", 3);
  expect(projectOf("acme/shop", "/acme/shop/work", 4)).toBeNull();
  // Read ahead, before it's anywhere in the history.
  expect(projectOf("acme/shop", "/acme/shop/work")).toBeNull();
  expect(projectOf("acme/shop", "/acme/shop/changes", 2)).toEqual(shop);
  cameBack("acme/shop");
  expect(projectOf("acme/shop", "/acme/shop/ci", 4)).toEqual(shop);
});

it("takes nothing from a cookie that isn't what it wrote", () => {
  for (const c of [null, "", "roll_repo_in=%", "roll_repo_in=%7B%7D", `roll_repo_in=${encodeURIComponent('[{"repo":1},null,"x"]')}`]) expect(openedIn(c)).toEqual([]);
});
