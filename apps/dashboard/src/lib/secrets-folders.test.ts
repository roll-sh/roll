import { expect, it } from "vitest";
import { everyFolder, foldersOf } from "./secrets-folders";

const folder = (path: string, folders: string[] = []) => ({ path, folders, rows: [], environments: [], previews: 0 });
/** A server with that answer, whatever it's asked, and what it was asked. `then`: what follows, by the folder it's asked to go on after. */
function server(answer: unknown, then: Record<string, unknown> = {}) {
  const asked: string[] = [];
  return { asked, read: async <T>(path: string) => (asked.push(path), (then[new URLSearchParams(path.split("?")[1]).get("after") ?? ""] ?? answer) as T) };
}

it("reads a project's folders in one question, and says when that isn't all of them", async () => {
  const grids = [folder("/", ["/a"]), folder("/a")];
  const all = server({ truncated: false, grids });
  expect(await foldersOf("prj_1", all.read)).toEqual({ grids, half: false });
  expect(await everyFolder("prj_1", all.read)).toEqual(grids);

  // One that holds a lot stops somewhere, and goes on after the last folder it gave.
  const long = server({ truncated: true, grids }, { "/a": { truncated: true, grids: [folder("/a b")] }, "/a b": { truncated: false, grids: [folder("/c")] } });
  expect(await everyFolder("prj_1", long.read)).toEqual([...grids, folder("/a b"), folder("/c")]);
  expect(long.asked).toEqual(["", "&after=%2Fa", "&after=%2Fa%20b"].map((x) => `/v1/secrets/projects/prj_1/grid?all=true${x}`));

  // One from before `all` answers with the top folder, one from before `after` with the same again.
  for (const [answer, asks] of [[folder("/", ["/a", "/b"]), 1], [{ truncated: true, grids }, 2]] as const) {
    const some = server(answer);
    expect(await foldersOf("prj_1", some.read)).toEqual({ grids: "grids" in answer ? grids : [answer], half: true });
    expect(some.asked).toHaveLength(asks);
    await expect(everyFolder("prj_1", some.read)).rejects.toThrow("more folders");
  }
  expect(await everyFolder("prj_1", server(folder("/")).read)).toEqual([folder("/")]);
  // Two servers while a release goes out: the second answer comes from the older one.
  expect(await foldersOf("prj_1", server({ truncated: true, grids }, { "/a": folder("/", ["/a", "/b"]) }).read)).toEqual({ grids, half: true });
});
