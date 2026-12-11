import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it, vi } from "vitest";

vi.mock("@/lib/bots-api", async (orig) => ({ ...(await orig()), viewerBots: { mentionable: vi.fn().mockResolvedValue([]) } }));
const { Composer } = await import("./comments");

/** An unsent comment stays with its pull request for the tab's life (GitHub keeps it): away and
 *  back finds it, another pull request has its own, Preview shows it rendered, and a sent one is gone. */
it("keeps an unsent comment per subject, previews it, and forgets it once sent", async () => {
  const onPost = vi.fn().mockResolvedValue(true);
  const box = (id: string) => <Composer repo="acme/web" kind="change" id={id} onBots={() => {}} onPost={onPost} />;
  const first = render(box("chg_1"));
  await userEvent.type(screen.getByRole("combobox", { name: "Comment" }), "Looks **good**");
  first.unmount();

  const other = render(box("chg_12"));
  expect(screen.getByRole("combobox", { name: "Comment" })).toHaveValue("");
  other.unmount();

  render(box("chg_1"));
  expect(screen.getByRole("combobox", { name: "Comment" })).toHaveValue("Looks **good**");
  await userEvent.click(screen.getByRole("tab", { name: "Preview" }));
  expect(screen.getByRole("tabpanel", { name: "Preview" }).querySelector("strong")?.textContent).toBe("good");
  await userEvent.click(screen.getByRole("button", { name: "Comment" }));
  expect(onPost).toHaveBeenCalledWith("Looks **good**");
  expect(screen.getByRole("combobox", { name: "Comment" })).toHaveValue("");
});
