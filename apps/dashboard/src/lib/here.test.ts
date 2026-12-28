import { expect, it } from "vitest";
import { saidFrom, sayFrom } from "./here";

const api = { name: "api", href: "/dashboard/agents/project/prj_1", what: "a project on ada-mbp, acme/api" };

it("a message carries the page it was written from, and reads back as its own words and the page", () => {
  const sent = sayFrom("why is this slow?", api);
  expect(sent).toBe("why is this slow?\n\n> Asked from [api](/dashboard/agents/project/prj_1): a project on ada-mbp, acme/api");
  expect(saidFrom(sent)).toEqual({ text: "why is this slow?", from: api });
  expect(sayFrom("hi", null)).toBe("hi");
  // The roster's last line: one line, cut at 200 characters.
  expect(saidFrom("why is this slow? > Asked from [api](/dashboard/ag")).toEqual({ text: "why is this slow?", from: null });
  // A name can't end the link, and words that only look like the line stay the person's.
  expect(saidFrom(sayFrom("x", { name: "a [b] c", href: "/dashboard/x" })).from).toEqual({ name: "a b c", href: "/dashboard/x" });
  const quoted = "see\n\n> Asked from [api](/dashboard/x)\nwhat does that mean?";
  expect(saidFrom(quoted)).toEqual({ text: quoted, from: null });
});
