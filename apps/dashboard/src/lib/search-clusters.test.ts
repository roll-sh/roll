import { expect, it } from "vitest";
import { stoppedDelete } from "./search-clusters";

it("says for a week why a cluster somebody deleted is in the list again", () => {
  const day = 86_400, shown = 1_766_500_000;
  const c = { delete_stopped: { began_at: shown - day, shown_at: shown } };
  expect(stoppedDelete(c, shown + 6 * day)).toMatch(/^deletion didn't finish on Dec 2\d\. Delete it again if you don't need it\.$/);
  expect(stoppedDelete(c, shown + 8 * day)).toBeNull();
  expect(stoppedDelete({}, shown)).toBeNull();
});
