import { render, screen } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import type { ProjectFindings } from "@roll/secrets/types";
import { forgetKnown } from "@/lib/known";
import { SecretsToFix } from "./secrets-to-fix";

const found: ProjectFindings = {
  project: "prj_1",
  project_name: "shop",
  findings: [{ issue: "sync_stopped", level: "serious", environment: "production", path: "/", key: "syn_8", detail: "netlify sync stopped: failing since 2026-12-24 06:13 UTC: netlify shop-docs: 401 Unauthorized; an admin resumes it once it's fixed" }],
};
const show = (answer: () => Response) => {
  forgetKnown();
  vi.stubGlobal("fetch", async () => answer());
  return render(<SecretsToFix projects={[found]} to={() => "/dashboard"} />);
};

it("names a sync that stopped by where it goes, and says why in words", async () => {
  const sync = { id: "syn_8", kind: "netlify", environment: "production", path: "/", target: { site: "shop-docs", token_key: "NETLIFY_AUTH_TOKEN" }, paused_at: 1, paused_why: "failing since 2026-12-24 06:13 UTC: netlify shop-docs: 401 Unauthorized; an admin resumes it once it's fixed" };
  const { container, unmount } = show(() => Response.json({ syncs: [sync], kinds: [] }));
  await screen.findByText("shop-docs");
  screen.getByText("Netlify refused NETLIFY_AUTH_TOKEN");
  expect(container.textContent).not.toMatch(/syn_8|401/);
  unmount();
  // Who may not read the project's syncs isn't told where it goes.
  const other = show(() => Response.json({ error: "no" }, { status: 403 }));
  await screen.findByText("its sign-in was refused");
  expect(other.container.textContent).not.toMatch(/syn_8|401/);
});
