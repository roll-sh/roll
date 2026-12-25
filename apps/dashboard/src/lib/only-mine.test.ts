import { expect, it } from "vitest";
import { Meanwhile, onlyMine, saveMine } from "./only-mine";

type Rule = { name: string; on?: boolean };
const on = (...names: string[]): Rule[] => names.map((name) => ({ name }));

/** A server that takes the list whole, and two people with it open. */
function server(list: Rule[], versions = false) {
  const it = { list, version: 1, before: undefined as (() => void) | undefined, writes: 0 };
  const theirs = (list: Rule[]) => ((it.list = list), it.version++);
  const of = {
    at: `rules ${Math.random()}`,
    read: async () => ({ list: it.list, ...(versions && { version: it.version }) }),
    write: async (list: Rule[], version?: number | string) => {
      it.before?.();
      it.before = undefined;
      if (versions && version !== it.version) throw Object.assign(new Error("it changed"), { status: 412 });
      it.writes++;
      theirs(list);
    },
    key: (r: Rule) => r.name,
  };
  return { it, theirs, of };
}

it("saves and takes back only my own entry of a list somebody else changed", async () => {
  const { it: at, theirs, of } = server(on("a", "b"));
  theirs(on("a", "b", "theirs"));
  // I still see a and b.
  const back = await saveMine(of, (now) => onlyMine(on("a", "b"), on("b", "mine"), now, of.key));
  expect(at.list).toEqual(on("b", "theirs", "mine"));
  theirs(on("theirs", "mine"));
  await back();
  expect(at.list).toEqual(on("theirs", "a"));
  // Mine alone, it's as it was, in its order.
  await (await saveMine(of, () => on("a", "theirs")))();
  expect(at.list).toEqual(on("theirs", "a"));
});

it("saves nothing when somebody else changed the same entry, also on the way back", async () => {
  const { it: at, theirs, of } = server(on("a"));
  const back = await saveMine(of, () => [{ name: "a", on: true }]);
  theirs([{ name: "a", on: false }, { name: "b" }]);
  await expect(back()).rejects.toThrow(Meanwhile);
  await expect(saveMine(of, (now) => onlyMine([{ name: "a", on: true }], [], now, of.key))).rejects.toThrow("stays as it is now");
  expect(at.list).toEqual([{ name: "a", on: false }, { name: "b" }]);
  expect(at.writes).toBe(1);
});

it("reads again when the server says somebody was faster, and keeps two changes at once apart", async () => {
  const { it: at, theirs, of } = server(on("a"), true);
  at.before = () => theirs(on("a", "faster"));
  await saveMine(of, (now) => [...now, { name: "mine" }]);
  expect(at.list).toEqual(on("a", "faster", "mine"));
  await Promise.all([saveMine(of, (now) => [...now, { name: "one" }]), saveMine(of, (now) => [...now, { name: "two" }])]);
  expect(at.list).toEqual(on("a", "faster", "mine", "one", "two"));
});
