import { expect, it } from "vitest";
import { copiesOf, type ResourceView } from "./workspace-resources";

/** A preview's copies are its project's resources' branches, whichever product: the ones it lists
 *  by ref, and an earlier push's, named after the preview; anything else is left alone. */
it("finds previews' copies of every kind, listed or named after their preview", () => {
  const v = (kind: string, ref: string, name = ref) => ({ kind, ref, name }) as ResourceView;
  const views = [v("stream", "st_1", "pv-abc234"), v("stream", "st_2", "pv-abc234-a75d2d5624"), v("queue", "pv-abc234"), v("tasks", "pv-zzz"), v("queue", "default")];
  copiesOf(views, [{ id: "pv_abc234", resources: [{ kind: "stream", parent: "st_main", ref: "st_1" }, { kind: "queue", parent: "jobs", ref: "pv-abc234" }] }]);
  expect(views.map((x) => x.parent)).toEqual(["st_main", "st_main", "jobs", undefined, undefined]);
});
