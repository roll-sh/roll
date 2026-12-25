import { expect, it } from "vitest";
import { paced } from "./pace";

it("reads a rate in the unit in which the most of it is at least 1", () => {
  const read = (of: (number | null)[], like: number[] = []) => {
    const r = paced({ series: { in: of, out: like } }, { key: "in", name: "In", like: "out" });
    return r.read(r.from!(() => of.at(-1)!)!, () => null).join("");
  };
  expect(read([0.0001, 12 / 86_400])).toBe("12 / day");
  expect(read([0.00042])).toBe("1.5 / hour");
  expect(read([1 / 3600])).toBe("1 / hour");
  expect(read([null, 1 / 60])).toBe("1 / min");
  expect(read([1240])).toBe("1,240 / sec");
  // The largest one picks it for all of them.
  expect(read([2, 0.5])).toBe("0.5 / sec");
  expect(read([0, 0])).toBe("0 / sec");
  // Beside one it's compared with it has the same unit, unless it would be next to nothing there.
  expect(read([20 / 86_400], [2 / 3600])).toBe("0.83 / hour");
  expect(read([20 / 86_400], [500])).toBe("20 / day");
});
