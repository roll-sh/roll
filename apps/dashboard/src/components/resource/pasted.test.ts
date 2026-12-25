import { describe, expect, it } from "vitest";
import { dotenvLine, read } from "./pasted";

const pairs = (text: string) => read(text).given.map((g) => [g.key, g.value]);

describe("what's pasted", () => {
  it("is a .env, and one bad line leaves the others alone", () => {
    expect(pairs("# the shop\nexport SITE_URL=https://example.com\nEMPTY=\nQUOTED='a # b'")).toEqual([["SITE_URL", "https://example.com"], ["EMPTY", ""], ["QUOTED", "a # b"]]);
    const bad = read("A=1\nnot a line\nB=2");
    expect(bad.given.map((g) => g.key)).toEqual(["A", "B"]);
    expect(bad.wrong).toEqual(["Line 2 has no ="]);
  });

  it("says what's wrong with each line, never what was in it", () => {
    expect(read('1A=example-lost\nMY KEY=example-lost\n=example-lost\nMY-KEY=example-lost\nQ="a" example-lost\nOPEN="example-lost').wrong).toEqual([
      "Line 1: a name can't start with a digit",
      "Line 2: a name can't have a space in it",
      "Line 3: there's no name before the =",
      "Line 4: a name can only have letters, digits and _",
      "Line 5: something comes after the closing quote",
      "Line 6: the quote isn't closed",
    ]);
  });

  it("is what Doppler writes: one object of names and values", () => {
    expect(pairs('{"PORT": 8080, "DEBUG": false, "NOTHING": null}')).toEqual([["PORT", "8080"], ["DEBUG", "false"], ["NOTHING", ""]]);
  });

  it("is what Infisical writes: a list, with notes and what's never shown", () => {
    expect(read('[{"key": "TOKEN", "value": "example-token", "comment": "the shop\'s", "sensitive": true}]').given).toEqual([{ key: "TOKEN", value: "example-token", comment: "the shop's", sensitive: true }]);
  });

  it("names what it left out, never its value", () => {
    const { given, wrong } = read('{"OK": "1", "NESTED": {"a": "example-inside"}, "no good": "example-lost"}');
    expect(given.map((g) => g.key)).toEqual(["OK"]);
    expect(wrong).toEqual(["NESTED isn't a single value", "Number 3: a name can't have a space in it"]);
  });

  it("is lines when it only looks like JSON", () => {
    expect(read("{oops").given).toEqual([]);
    expect(read("{oops").wrong).toHaveLength(1);
  });
});

it("writes a .env that reads back as it was", () => {
  const values = ["", "plain-1", "https://example.com/?a=1&b=2 #not a comment", "it's $HOME `x` \\n \"q\"", "two\nlines", "it's\r\nWindows", " around ", "back\\slash"];
  const text = values.map((v, i) => dotenvLine("K" + i, v)).join("\n") + "\n";
  expect(read(text)).toMatchObject({ wrong: [], given: values.map((value, i) => ({ key: "K" + i, value })) });
});
