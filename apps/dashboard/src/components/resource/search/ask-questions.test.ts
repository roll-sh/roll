import { expect, it } from "vitest";
import { startsOf } from "./ask-questions";

it("offers questions the model can answer from the fields it reads, or none", () => {
  expect(startsOf({ title: "name", text: ["description", "material", "care"] })).toEqual(["What is … made of?", "How do I look after …?", "Which one is good for …?", "What is … for?"]);
  expect(startsOf({ title: "title", text: ["page.body", "bodyText"] })).toEqual(["What is …?", "How do I …?", "What happens if …?"]);
  // One question, and names that say nothing about what's in them.
  expect(startsOf({ title: "name", text: ["warranty"] })).toEqual([]);
  expect(startsOf({ title: null, text: ["message", "f1"] })).toEqual([]);
});
