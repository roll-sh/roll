import { fireEvent, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, expect, it, vi } from "vitest";
import type { BotRow } from "@/lib/bots-api";
import { resetOrgs } from "@/lib/org-scope";
import type { Org } from "@/lib/orgs-api";

const bots = vi.hoisted(() => ({ copy: vi.fn() }));
vi.mock("@/lib/bots-api", async (orig) => ({ ...(await orig()), viewerBots: bots }));
vi.mock("@/lib/viewer", async (orig) => ({ ...(await orig()), useViewer: () => ({ status: "signed_in", user: null, handle: "ada" }) }));
const ask = vi.hoisted(() => ({ confirm: vi.fn() }));
vi.mock("../confirm-dialog", async (orig) => ({ ...(await orig()), confirmAction: ask.confirm }));

const { CopyTo } = await import("./copy-to");
const { Menu, MenuPopup, MenuTrigger } = await import("../agents/ui/menu");

const org = (name: string, display_name: string, role: Org["role"]) => ({ id: `org_${name}`, name, display_name, role, members: 3 }) as Org;
const bot = (owner: string) => ({ id: "bot_rev", owner, handle: "rev", display_name: "Rev" }) as BotRow;
const open = async (b: BotRow) => {
  const user = userEvent.setup();
  render(
    <Menu>
      <MenuTrigger>More</MenuTrigger>
      <MenuPopup>
        <CopyTo bot={b} />
      </MenuPopup>
    </Menu>,
  );
  await user.click(screen.getByRole("button", { name: "More" }));
  return user;
};

afterEach(() => resetOrgs());

it("copies a bot to another place its person runs, once they said yes, and offers no other", async () => {
  resetOrgs({ status: "ready", orgs: [org("acme", "Acme", "owner"), org("globex", "Globex", "admin"), org("initech", "Initech", "member")] });
  const user = await open(bot("acme"));
  await user.click(await screen.findByRole("menuitem", { name: "Copy to" }));
  const globex = await screen.findByRole("menuitem", { name: "Globex" });
  expect(screen.getByRole("menuitem", { name: "Personal" })).toBeInTheDocument();
  expect(screen.queryByRole("menuitem", { name: "Acme" })).toBeNull();
  expect(screen.queryByRole("menuitem", { name: "Initech" })).toBeNull();

  ask.confirm.mockResolvedValue(true);
  bots.copy.mockResolvedValue({ ...bot("globex"), id: "bot_2" });
  fireEvent.click(globex);
  await vi.waitFor(() => expect(bots.copy).toHaveBeenCalledWith("acme", "rev", "globex"));
  expect(ask.confirm.mock.calls[0][0]).toContain("Copy Rev to Globex?");
});

it("isn't there for a bot of an owner its viewer doesn't run", async () => {
  resetOrgs({ status: "ready", orgs: [org("acme", "Acme", "owner"), org("initech", "Initech", "member")] });
  await open(bot("initech"));
  expect(screen.queryByRole("menuitem", { name: "Copy to" })).toBeNull();
});
