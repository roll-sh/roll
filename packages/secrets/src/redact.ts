import type { Values } from "./types.js";

const inspect = Symbol.for("nodejs.util.inspect.custom");

/** A `Values` named by its keys only, never a value, as the other clients print theirs. */
function describe(v: Values): string {
  return `Values{keys: [${Object.keys(v.values).sort().join(", ")}], problems: ${v.problems.length}, leases: ${v.leases.length}}`;
}

/**
 * `v` with `toString`, `toJSON` and Node's `util.inspect` naming its keys only, so a logged,
 * printed or stringified `Values` (`console.log`, `JSON.stringify`, an error reporter's breadcrumbs)
 * never carries a value. The values are read only explicitly, through `v.values`. The methods aren't
 * enumerable, so spreading or `structuredClone` copies the data alone.
 */
export function redacted<T extends Values>(v: T): T {
  Object.defineProperties(v, {
    toString: { value: () => describe(v), enumerable: false, configurable: true, writable: true },
    toJSON: { value: () => ({ keys: Object.keys(v.values).sort(), problems: v.problems.length, leases: v.leases.length }), enumerable: false, configurable: true, writable: true },
    [inspect]: { value: () => describe(v), enumerable: false, configurable: true, writable: true },
  });
  return v;
}
