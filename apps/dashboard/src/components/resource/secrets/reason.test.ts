import { expect, test } from "vitest";
import { plainly, thing } from "./reason";

const who = (id: string) => ({ usr_iris: "iris", usr_me: "you" })[id] ?? "somebody who left";
const about = { who, what: thing({ kind: "outside_database", ref: "odb_1" }, { name: () => "billing" }) };
const says = (raw: string) => plainly(raw, about)?.says;

test("a reason of the server's is one sentence, with names and no ids", () => {
  // As the server words them (roll-secrets/src/{sweep,read,saas,backup_schedule,notifications}.rs).
  const lapsed = (by: string) => `outside_database odb_1: ${by} linked it and may no longer reach what it hands out there: someone who may links it again`;
  expect(says(lapsed("usr_iris"))).toBe("iris linked it, but can't use the billing database any more. Anyone who can use it may unlink it here, then link it anew.");
  expect(says(lapsed("usr_me"))).toBe("You linked it, but can't use the billing database any more. Anyone who can use it may unlink it here, then link it anew.");
  expect(says(lapsed("usr_gone"))).toBe("Whoever linked it has left. Anyone who can use it may unlink it here, then link it anew.");
  expect(says("usr_iris set this schedule up and may no longer manage and read the whole project: an admin sets it up again")).toBe("iris set it up, but can't read everything here any more. An admin can set it up again.");
  expect(says("usr_iris may no longer read production")).toBe("iris can't read these any more.");
});

test("what a sentence leaves out is kept, and what has none is said to have none", () => {
  expect(plainly("openai answered 401 creating a key", { what: "openai" })).toEqual({ says: "openai refused roll's sign-in.", more: true });
  // Somebody else's refusal on the way isn't its own.
  expect(plainly("creating a login: the gateway answered 403", about)).toBeUndefined();
  expect(plainly("something new", about)).toBeUndefined();
});

test("a thing is never called by its id", () => {
  expect(thing({ kind: "postgres", ref: "prj_1" }, { name: (l) => l.ref })).toBe("the database it comes from");
  expect(thing({ kind: "bucket", ref: "assets" }, { name: (l) => l.ref })).toBe("the assets bucket");
});
