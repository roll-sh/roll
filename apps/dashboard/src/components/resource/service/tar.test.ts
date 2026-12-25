import { expect, it } from "vitest";
import { tarOf } from "@/lib/bundle";
import { onlyFile } from "./tar";

const text = (s: string) => new TextEncoder().encode(s);
/** An entry of another kind, which `tarOf` never writes. */
async function as(type: string, link = "") {
  const all = new Uint8Array(await tarOf([{ path: "app", data: text("") }]).arrayBuffer());
  all.set(text(type), 156);
  all.set(text(link), 157);
  return new Blob([all]);
}

it("gives one file as itself, whatever its name, and leaves a folder as it is", async () => {
  for (const path of ["report.csv", "a".repeat(130) + ".csv"]) {
    const got = await onlyFile(tarOf([{ path, data: text("sku,sold\n") }]));
    expect(got && "file" in got && (await got.file.text())).toBe("sku,sold\n");
  }
  expect(await onlyFile(await as("5"))).toBeUndefined();
  expect(await onlyFile(await as("2", "/data/today.log"))).toEqual({ link: "/data/today.log" });
  expect(await onlyFile(new Blob(["not a tar"]))).toBeUndefined();
});
