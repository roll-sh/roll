import { expect, test } from "vitest";
import { didTo, renaming } from "./words";

test("a rename says who is let out and who is let in", () => {
  const said = (list: string) => `${list} name staging or stage by its slug, so renaming re-points them: change them first, or confirm with ?confirm=stage`;
  expect(renaming(said("lee's role (staging), token deploy script (tok_1, staging), identity CI (stage)"), "staging")).toBe("Lee's role and the token deploy script still say staging, so they let nobody in until you change that. The identity CI says the new name already, and lets them in then.");
  expect(renaming(said("group Web's role (staging), 3 more"), "staging")).toBe("The group Web's role still says staging, so it lets nobody in until you change that. The same goes for 3 more.");
  // Said another way one day, it's shown as it came.
  expect(renaming("a sync writes there", "staging")).toBe("A sync writes there");
});

test("a request says a value changed only to somebody who may know", () => {
  expect(didTo({ what: ["changed", "comment"], from_fp: "a1", to_fp: "b2" })).toBe("Changed, comment");
  expect(didTo({ what: ["changed"], from_fp: "a1", to_fp: "a1" })).toBe("Same value");
  expect(didTo({ what: ["changed", "comment"], from_fp: null, to_fp: null })).toBe("Can't tell if it changed, comment");
  expect(didTo({ what: ["added"], from_fp: null, to_fp: null })).toBe("Added");
  expect(didTo({ what: ["moved from /payments"], from_fp: "a1", to_fp: "a1" })).toBe("Moved from payments");
});
