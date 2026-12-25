import { afterEach, expect, test, vi } from "vitest";
import { nosqlApi, type NosqlDb, type PatchNosqlReq } from "@/lib/nosql-api";
import { ApiError } from "@/lib/roll-api";
import { hideOne } from "./masking";

afterEach(() => vi.restoreAllMocks());

/** A server that takes the list whole, and refuses one made from an older version. */
function server(masking: Record<string, string>) {
  const it = { masking, masking_version: 1, before: undefined as (() => void) | undefined };
  const others = (column: string, as: string) => ((it.masking = { ...it.masking, [column]: as }), it.masking_version++);
  vi.spyOn(nosqlApi, "get").mockImplementation(async () => ({ ...it }) as unknown as NosqlDb);
  vi.spyOn(nosqlApi, "update").mockImplementation(async (_, patch: PatchNosqlReq) => {
    it.before?.();
    it.before = undefined;
    if (patch.masking_version !== it.masking_version) throw new ApiError("it changed", 409);
    Object.assign(it, { masking: patch.masking, masking_version: it.masking_version + 1 });
    return { ...it } as unknown as NosqlDb;
  });
  return { it, others };
}

test("hiding, showing and undoing a column leave what somebody else hid", async () => {
  const { it, others } = server({ "s.t.a": "mask_null()" });
  others("s.t.b", "mask_default()");
  expect((await hideOne("n1", "s.t.a", null)).was).toBe("mask_null()");
  expect(it.masking).toEqual({ "s.t.b": "mask_default()" });
  // Between reading and saving.
  it.before = () => others("s.t.c", "mask_null()");
  await hideOne("n1", "s.t.a", "mask_null()", null);
  expect(it.masking).toEqual({ "s.t.a": "mask_null()", "s.t.b": "mask_default()", "s.t.c": "mask_null()" });
  // Two at once from here.
  await Promise.all([hideOne("n1", "s.t.d", "mask_null()"), hideOne("n1", "s.t.b", null)]);
  expect(Object.keys(it.masking).sort()).toEqual(["s.t.a", "s.t.c", "s.t.d"]);
});

test("the way back doesn't undo what somebody made of the column since", async () => {
  const { it, others } = server({});
  const { was } = await hideOne("n2", "s.t.a", "mask_default()");
  others("s.t.a", "mask_null()");
  await expect(hideOne("n2", "s.t.a", was, "mask_default()")).rejects.toThrow("stays as it is");
  expect(it.masking).toEqual({ "s.t.a": "mask_null()" });
});
