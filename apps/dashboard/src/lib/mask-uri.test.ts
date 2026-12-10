import { expect, it } from "vitest";
import { maskUri } from "./roll-api";

/** A connection URL shown where nobody asked to reveal it hides its password, whatever its scheme:
 *  only Postgres's was hidden, so a queue's `amqp://guest:guest@…` showed whole on Home. */
it("hides a connection URL's password, whatever its scheme", () => {
  expect(maskUri("postgres://app:s3cret@db.roll.test:5432/main")).toBe("postgres://app:••••••••@db.roll.test:5432/main");
  expect(maskUri("amqp://guest:guest@127.0.0.1:27672/%2F")).toBe("amqp://guest:••••••••@127.0.0.1:27672/%2F");
  expect(maskUri("rediss://default:p%40ss@cache.roll.test:6380")).toBe("rediss://default:••••••••@cache.roll.test:6380");
  // Nothing to hide: no password, or none in the URL's authority.
  expect(maskUri("amqp://127.0.0.1:27672/%2F")).toBe("amqp://127.0.0.1:27672/%2F");
  expect(maskUri("https://roll.test/a:b@c")).toBe("https://roll.test/a:b@c");
});
