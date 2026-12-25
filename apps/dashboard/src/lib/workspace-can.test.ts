import { expect, it } from "vitest";
import { canDo, type ProjectCan } from "./workspace-api";

const answer: ProjectCan = {
  project: { can: ["read", "write"], ask: [], arrange: true, create: ["redis"] },
  resources: {
    secrets: {
      protected: true,
      can: ["read"],
      ask: ["reveal"],
      environments: {
        production: { protected: true, can: ["read"], ask: ["reveal"] },
        development: { protected: false, can: ["read", "write", "reveal"], ask: [] },
      },
    },
    "redis:db_x": { protected: false, can: ["read", "reveal"], ask: [] },
    "repo:acme/api": null,
    "search:cl_away": null,
  },
  until: null,
  next: null,
};

it("answers for the environment, and for the strictest where it isn't known", () => {
  expect(canDo(answer, "secrets", "development", "reveal")).toBe("yes");
  expect(canDo(answer, "secrets", "production", "reveal")).toBe("ask");
  for (const env of ["made-yesterday", "constructor", undefined]) expect(canDo(answer, "secrets", env, "reveal")).toBe("ask");
  expect(canDo(answer, "secrets", "made-yesterday", "write")).toBe("no");
  // A database has no environments: one answer, whatever the page is on.
  expect(canDo(answer, "redis:db_x", "production", "reveal")).toBe("yes");
});

it("is a no until it's there, leaves a repo to roll code, and never says no for a card roll couldn't read", () => {
  expect(canDo(undefined, "secrets", "development", "read")).toBe("no");
  expect(canDo(answer, "redis:gone", undefined, "read")).toBe("no");
  expect(canDo(answer, "repo:acme/api", undefined, "write")).toBe("product");
  expect(canDo(answer, "search:cl_away", undefined, "write")).toBe("unread");
  expect([canDo(answer, "project", undefined, "write"), canDo(answer, "project", undefined, "admin")]).toEqual(["yes", "no"]);
});
