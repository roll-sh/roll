import { expect, it } from "vitest";
import { against, startsOn, theOld } from "./elsewhere";

const at = (id: string, env: string, here: boolean, fp?: string) => ({ id, env, here, path: "/", fp });

it("starts with the value that leaked, never with another one of the same name", () => {
  const spots = [at("a", "development", true, "test"), at("b", "staging", true, "live"), at("c", "production", true, "live"), at("d", "production", false), at("e", "development", false)];
  expect([...startsOn(spots, [{ env: "production", path: "/" }])]).toEqual(["b", "c", "d"]);
  // Nobody knows where it leaked: all of them.
  expect(startsOn(spots, []).size).toBe(5);
  // Who can't open values isn't told which are the same.
  expect([...startsOn(spots.map((s) => ({ ...s, fp: "" })), [{ env: "production", path: "/" }])]).toEqual(["c", "d"]);
});

it("says how a place compares only where both values may be opened", () => {
  const leaked = [{ env: "production", path: "/" }];
  const say = (spots: ReturnType<typeof at>[]) => spots.map((s) => against(s, theOld(spots, leaked)));
  expect(say([at("a", "development", true, "test"), at("b", "staging", true, "live"), at("c", "production", true, "live"), at("d", "staging", false)])).toEqual(["other", "same", "same", "unknown"]);
  // Production is shut for this person, so nothing is said about Development.
  expect(say([at("a", "development", true, "live"), at("c", "production", true, "")])).toEqual(["unknown", "same"]);
});
