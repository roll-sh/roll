import { engine, madePath } from "./data";
import type { Giving } from "./searches";

/** Makes searches in an index follow a list that's there. It stays open all the while, and is as it was when a step is refused. */
export async function give(cluster: string, index: string, g: Giving) {
  const at = madePath(cluster, index);
  // Settings like these are only taken by an index that opens anew, which it does in the same step.
  const set = (to: Giving["settings"]) => engine("PUT", `${at}/settings?reopen=true`, to);
  await set(g.settings);
  try {
    await engine("PUT", `${at}/mapping`, g.mapping);
  } catch (e) {
    await set(g.back).catch(() => {});
    throw e;
  }
}
