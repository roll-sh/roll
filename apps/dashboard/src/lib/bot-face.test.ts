import { expect, it } from "vitest";
import { faceSeeds, seedOf } from "./bot-color";
import { botFace, BUILDS, faceKey, faceTraits, isShape } from "./bot-face";

it("mixes silhouettes in the short row and offers every build once, including a saved face in the profile", () => {
  const taken = [seedOf("roll", "ada"), seedOf("roll", "leo")];
  const seeds = faceSeeds(taken);
  const full = seeds.map((seed) => `bot:${seed}`);
  const builds = (list: string[]) => list.map((seed) => faceTraits(seed).build);
  const first = full.slice(0, 7);
  expect(builds(full).sort()).toEqual([...BUILDS].sort());
  expect(builds(first).filter(isShape)).toHaveLength(5);
  for (const build of builds(taken)) expect(builds(first)).not.toContain(build);
  for (const seed of seeds) expect(seed).toMatch(/^[a-z0-9_-]{1,64}$/);

  const selected = first[0];
  const profile = faceSeeds(taken, selected, first).map((seed) => `bot:${seed}`);
  expect(builds([selected, ...profile]).sort()).toEqual([...BUILDS].sort());
  for (const build of builds(first)) expect(builds(profile.slice(0, 9))).not.toContain(build);
  for (const seed of [...taken, ...first]) expect(profile.map(faceKey)).not.toContain(faceKey(seed));
});

it("keeps a picked face across colours, sizes and handles, including earlier plain seeds", () => {
  expect(faceKey("bot:4p3k6m9x")).toBe("jaw/wide/none/o");
  expect(faceKey("bot:58hv2r")).toBe("lens/visor/none/dots");
  for (const seed of faceSeeds([])) {
    const preview = seedOf("roll", "new", { kind: "generated", seed, color: "teal" });
    const saved = seedOf("roll", "ivy", { kind: "generated", seed, color: "slate" });
    const { build, eyeKind, top, mouthKind } = botFace(preview, 30);
    for (const size of [16, 24, 28, 84, 256]) expect(botFace(saved, size)).toMatchObject({ build, eyeKind, top, mouthKind });
  }
});
