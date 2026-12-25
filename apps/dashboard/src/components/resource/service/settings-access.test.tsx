import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import { ConfirmHost } from "@/components/confirm-dialog";
import { appsApi, type Environment } from "@/lib/apps-api";
import { GetsIn } from "./settings-access";
import type { Settings } from "./settings-save";

vi.mock("@/lib/roll-api", async (original) => ({ ...(await original<object>()), callQuiet: vi.fn(async () => []) }));

it("makes a private link of its own each time, once somebody said yes, and shows it once", async () => {
  const sent = vi.spyOn(appsApi, "putEnvironment").mockResolvedValue({} as Environment);
  const s = {
    service: { id: "svc_1", name: "shop", run: {} },
    env: { name: "production", url: "https://shop.roll.test", private: true },
    may: { deploy: true },
    desk: { project: { resources: [] }, app: { id: "svc_1" }, again: async () => {} },
    kept: { keep: vi.fn() },
    put: vi.fn(),
  } as unknown as Settings;
  const shown = () => screen.queryByText(/roll_access=/)?.textContent;
  const { unmount } = render(<><GetsIn s={s} /><ConfirmHost /></>);
  expect(shown()).toBeUndefined();
  const links: string[] = [];
  for (const turn of [1, 2]) {
    fireEvent.click(screen.getByRole("button", { name: "Make a new link" }));
    const yes = await screen.findByRole("button", { name: "Make a new one" });
    expect(sent).toHaveBeenCalledTimes(turn - 1);
    fireEvent.click(yes);
    await waitFor(() => expect(sent).toHaveBeenCalledTimes(turn));
    const token = (sent.mock.calls[turn - 1][2].access as { token: string }).token;
    expect(token).toMatch(/^[a-z0-9]{32}$/);
    await waitFor(() => expect(shown()).toBe(`https://shop.roll.test/?roll_access=${token}`));
    links.push(shown()!);
  }
  expect(links[0]).not.toBe(links[1]);
  unmount();
  render(<GetsIn s={s} />);
  expect(shown()).toBeUndefined();
});

it("ends one way in and leaves the others, where the server says which there are", async () => {
  const sent = vi.spyOn(appsApi, "putEnvironment").mockReset().mockResolvedValue({} as Environment);
  const s = {
    service: { id: "svc_1", name: "shop", run: {} },
    env: { name: "production", url: "https://shop.roll.test", private: true, password: true, link: true, bypass: true, callers: ["web/production"] },
    may: { deploy: true },
    desk: { project: { resources: [] }, app: { id: "svc_1" }, again: async () => {} },
    kept: { keep: vi.fn() },
    put: vi.fn(),
  } as unknown as Settings;
  render(<><GetsIn s={s} /><ConfirmHost /></>);
  expect(screen.queryByText(/This page can't see/)).toBeNull();
  fireEvent.click(screen.getByRole("button", { name: "Don't let in: whoever has a link" }));
  const yes = await screen.findByRole("button", { name: "End it" });
  expect(sent).not.toHaveBeenCalled();
  fireEvent.click(yes);
  await waitFor(() => expect(sent).toHaveBeenCalledWith("svc_1", "production", { access: { callers: ["web/production"], keep: ["password", "bypass_sha256"] } }));
});
