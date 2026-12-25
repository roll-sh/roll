import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, it, vi } from "vitest";
import { MarkStateProvider } from "@/components/mark-state";
import type { Org } from "@/lib/orgs-api";
import { ApiError } from "@/lib/roll-api";
import type { Leaving } from "./leaving";
import { OutOfOrg } from "./out-of-org";

const { calls, fails, answer } = vi.hoisted(() => ({ calls: [] as string[], fails: new Set<string>(), answer: { now: null as unknown } }));
vi.mock("@/lib/roll-api", async (orig) => ({
  ...(await orig<object>()),
  callQuiet: vi.fn(async () => answer.now),
  call: vi.fn(async (method: string, path: string) => {
    calls.push(`${method} ${path}`);
    if (fails.has(path)) throw new ApiError("it isn't answering", 503);
  }),
}));
vi.mock("@/lib/orgs-api", async (orig) => ({ ...(await orig<object>()), orgsApi: { removeMember: async () => void calls.push("removed"), leave: async () => void calls.push("left") } }));

const org = { id: "org_1", name: "acme", display_name: "Acme" } as Org;
const KEY = "/v1/storage/buckets/invoices/keys/bk_1";
const ROLE = "/v1/access/elevations/apr_1";
const left: Leaving = {
  ends: { projects: 1, repositories: 0, tokens: 0, shares: 0, leases: 0 },
  stays: [],
  several: 0,
  projects: [{ id: "prj_1", name: "shop", can_end: true, unnamed: 0, unheard: [], knows: [], keys: [{ opens: "bucket", ref: "invoices", card: "invoices", id: "bk_1", name: "month-end" }], yeses: [{ id: "apr_1", handle: "lee", role: "admin", environment: "production", until: Date.now() + 36e5, others: [] }] }],
};
const ask = (me = false) => {
  const close = vi.fn(), out = vi.fn();
  render(
    <MarkStateProvider>
      <OutOfOrg org={org} who={me ? { user: "me", handle: "", me } : { user: "usr_tom", handle: "tom" }} close={close} out={out} />
    </MarkStateProvider>,
  );
  return { close, out };
};

beforeEach(() => {
  calls.length = 0;
  fails.clear();
  answer.now = left;
});

/** docs/members.md: a key may run something, so it ends only when ticked; a role somebody has through their yes ends unless it's unticked. */
it("takes somebody out first, then ends what's ticked, and says what goes on", async () => {
  fails.add(KEY);
  const { close } = ask();
  await userEvent.click(await screen.findByRole("checkbox", { name: /month-end/ }));
  await userEvent.click(screen.getByRole("button", { name: "Remove and end 1 key and 1 role" }));
  expect(await screen.findByText(/month-end \(invoices\) still goes on/)).toBeInTheDocument();
  expect(calls).toEqual(["removed", `DELETE ${KEY}`, `DELETE ${ROLE}`]);
  expect(close).not.toHaveBeenCalled();
});

it("ends no key nobody ticked, and no role that was unticked", async () => {
  const { close } = ask();
  await userEvent.click(await screen.findByRole("checkbox", { name: /lee/ }));
  await userEvent.click(screen.getByRole("button", { name: "Remove" }));
  await waitFor(() => expect(close).toHaveBeenCalled());
  expect(calls).toEqual(["removed"]);
});

it("ends one's own keys before leaving, and stays in when one won't end", async () => {
  fails.add(KEY);
  const { close } = ask(true);
  await userEvent.click(await screen.findByRole("checkbox", { name: /month-end/ }));
  await userEvent.click(screen.getByRole("button", { name: "Leave and end 1 key" }));
  expect(await screen.findByRole("alert")).toHaveTextContent("You're still in Acme: month-end couldn't be ended.");
  expect(calls).toEqual([`DELETE ${KEY}`]);
  expect(close).not.toHaveBeenCalled();
});

it("says how many secrets they opened, where that's known, and what nobody here can see", async () => {
  const secrets = (opened: number, whole = false) => ({ could: true, opened, whole, backup: false });
  answer.now = { ...left, unchecked: 2, projects: [{ ...left.projects[0], secrets: secrets(0) }, { ...left.projects[0], id: "prj_2", name: "docs", secrets: secrets(4) }] };
  ask();
  expect(await screen.findByText(/tom could read the secrets of docs and shop\. In the last 90 days they opened at least 4 in docs\./)).toBeInTheDocument();
  expect(screen.getByText(/2 projects' secrets: only their admins/)).toBeInTheDocument();
});
