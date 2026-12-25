import { expect, test } from "vitest";
import { failedOf, nowhere, partsOf, placeOf, sourceOf } from "./imports";

test("what's typed becomes the address the server takes, and back", () => {
  const typed = { ...nowhere, address: "db.example.com", user: "reader", password: "p@ss:w/rd?", tls: true };
  const made = sourceOf(typed);
  expect(made).toEqual({ from: "cql://reader:p%40ss%3Aw%2Frd%3F@db.example.com:9042?ssl=true" });
  expect({ ...nowhere, ...partsOf((made as { from: string }).from) }).toEqual({ ...typed, address: "db.example.com:9042" });
  expect(sourceOf({ ...nowhere, kind: "backup", address: "my-backups/cassandra/", tag: "sm_1", region: "eu-west-1" })).toEqual({ from: "s3://my-backups/cassandra?tag=sm_1&region=eu-west-1" });
  expect(partsOf("s3://b/x?tag=t&endpoint=https://e.com")).toMatchObject({ kind: "backup", address: "s3://b/x", tag: "t", endpoint: "https://e.com" });
  expect(partsOf("db.example.com")).toBeNull();
});

test("a wrong part says which and why", () => {
  expect(sourceOf(nowhere)).toMatchObject({ part: "address" });
  expect(sourceOf({ ...nowhere, address: "http://db" })).toMatchObject({ part: "address" });
  expect(sourceOf({ ...nowhere, address: "db", password: "x" })).toMatchObject({ part: "user" });
  expect(sourceOf({ ...nowhere, kind: "backup", address: "s3://" })).toMatchObject({ part: "address" });
});

test("a list names the machine, never who signed in", () => {
  expect(placeOf("cql://reader:***@db.example.com:9042?ssl=true")).toBe("db.example.com");
  expect(placeOf("s3://b/x?tag=t")).toBe("b/x");
});

test("one that failed says what to do about it, where that's known", () => {
  const from = "cql://reader:***@db.example.com:9042";
  expect(failedOf("connecting to db.example.com:9042: BAD_CREDENTIALS: Username and/or password are incorrect", from).says).toBe("db.example.com doesn't take this user and password.");
  expect(failedOf("recreating keyspace from shop: Unknown property 'tablets' (the source is ScyllaDB, this database's dialect is cassandra)", from).says).toContain("It's ScyllaDB there and Cassandra here");
  // The same kind on both sides: what the server says is the reason.
  expect(failedOf("recreating table from shop: No such type (the source is Cassandra, this database's dialect is cassandra)", from)).toEqual({ says: "Recreating table from shop: No such type (the source is Cassandra, this database's dialect is cassandra)" });
});
