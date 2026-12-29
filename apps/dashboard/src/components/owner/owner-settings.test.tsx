import { render, screen } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import { MarkStateProvider } from "@/components/mark-state";
import type { Org } from "@/lib/orgs-api";
import type { CodeInfo, Owner } from "@/lib/code-api";
import { OwnerSettings } from "./owner-member";

const { at } = vi.hoisted(() => ({ at: { hash: "" } }));
vi.mock("@tanstack/react-router", async (orig) => ({ ...(await orig<object>()), useRouter: () => ({ invalidate: async () => {} }), useLocation: ({ select }: { select: (l: { hash: string }) => unknown }) => select(at) }));
vi.mock("@/components/link", () => ({ Link: ({ activeOptions: _, ...p }: { activeOptions?: unknown } & React.ComponentProps<"a">) => <a {...p} /> }));
vi.mock("@/lib/accounts-session", async (orig) => ({ ...(await orig<object>()), useSession: () => ({ status: "signed_in", user: { id: "usr_maya", handle: "maya" } }) }));
vi.mock("@/components/code/owner", () => ({ OwnerPanels: ({ place }: { place: string }) => <p>{place} panels</p> }));
vi.mock("./org-settings", () => ({ OrgSettings: ({ place }: { place: string }) => <p>{place} sections</p> }));
vi.mock("../confirm-dialog", () => ({ ConfirmHost: () => null }));

const owner = { name: "acme", display_name: "Acme", bio: "", url: "" } as Owner;
const org = { id: "org_1", name: "acme", display_name: "Acme", role: "owner" } as Org;
const open = (hash: string) => {
  at.hash = hash;
  const { unmount } = render(
    <MarkStateProvider>
      <OwnerSettings owner={owner} repos={[]} info={{} as CodeInfo} org={org} />
    </MarkStateProvider>,
  );
  const title = screen.getByRole("heading", { level: 1 }).textContent;
  unmount();
  return title;
};

// The rest of roll links to what a place holds: a runner's page, a review's settings, ⌘K's "members".
it("a link to something in an owner's settings opens the place that holds it", () => {
  expect(["", "ci-runners", "review-apps", "billing", "members", "tokens", "danger", "gone"].map(open)).toEqual(["Profile", "CI", "Review apps", "Reviews and CI spending", "People", "Agents and tokens", "Rename or delete", "Profile"]);
});
