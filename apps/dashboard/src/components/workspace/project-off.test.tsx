import { render, waitFor } from "@testing-library/react";
import type { ReactNode } from "react";
import { afterEach, expect, it, vi } from "vitest";

// The page's frame: not what's under test.
vi.mock("../app-shell", () => ({ AppShell: ({ children }: { children: ReactNode }) => <div>{children}</div> }));

/** What the page of a project with an app, a Postgres and a Redis asks of a server that runs `products`. */
async function asked(products: string[]) {
  const paths: string[] = [];
  const json = (body: unknown, status = 200) => new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });
  vi.stubGlobal("fetch", async (input: string | URL | Request) => {
    const path = new URL(input instanceof Request ? input.url : String(input), "http://roll.test").pathname;
    paths.push(path);
    if (path === "/v1/info") return json({ version: "t", node: "n", products });
    if (path === "/v1/workspace/projects") {
      const at = (kind: string, ref: string, x: number) => ({ kind, ref, x, y: 48, added_at: 1 });
      return json([{ id: "prj_1", name: "shop", role: "admin", created_at: 1, resources: [at("service", "svc_1", 48), at("postgres", "proj_1", 400), at("redis", "rdb_1", 800)] }]);
    }
    return json({ error: "not here", code: "not_found" }, 404);
  });
  // A fresh page each time: the store and what the server runs are read once.
  vi.resetModules();
  const [{ loadWorkspace }, { ProjectPage }, { MarkStateProvider }] = await Promise.all([import("@/lib/workspace-store"), import("./project-page"), import("../mark-state")]);
  await loadWorkspace();
  const { unmount } = render(
    <MarkStateProvider>
      <ProjectPage id="prj_1" />
    </MarkStateProvider>,
  );
  await waitFor(() => expect(paths.some((p) => p.startsWith("/v1/workspace/projects/prj_1/"))).toBe(true));
  // What it asks once it stands.
  await new Promise((done) => setTimeout(done, 300));
  unmount();
  const of = (start: string) => paths.filter((p) => p.startsWith(start));
  return { apps: of("/v1/apps"), postgres: [...of("/v1/projects"), ...of("/v1/endpoints"), ...of("/v1/branches")] };
}

afterEach(() => vi.unstubAllGlobals());

it("asks nothing of apps and Postgres on a server that runs neither, cards of theirs or not", async () => {
  const both = await asked(["workspace", "apps", "postgres", "redis"]);
  expect(both.apps).not.toEqual([]);
  expect(both.postgres).not.toEqual([]);
  expect(await asked(["workspace", "redis"])).toEqual({ apps: [], postgres: [] });
});
