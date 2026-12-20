import { act, fireEvent, render, screen, within } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import { ConfirmHost } from "@/components/confirm-dialog";
import { api } from "@/test/api";
import { PicturesPanel } from "./repo-settings";

vi.mock("@/lib/code-api", async (orig) => ({ ...(await orig()), ...(await import("@/test/api")).apiModule }));

/** A repo's pictures (settings, Pictures): who uploaded each and whether something links it, and
 *  its admins take one down. */
it("lists a repo's pictures and takes one down", async () => {
  const pic = { id: "att_1", name: "spam.png", content_type: "image/png", size: 3 << 20, by: "mallory", linked: true, outside: true, created_at: 0, url: "https://api.example/v1/code/repos/acme/web/attachments/att_1" };
  api.pictures.mockResolvedValue({ items: [pic], linked_bytes: 3 << 20, outside_bytes: 3 << 20 });
  api.deletePicture.mockResolvedValue(undefined);
  render(
    <>
      <PicturesPanel repo="acme/web" />
      <ConfirmHost />
    </>,
  );
  expect(await screen.findByText("spam.png")).toBeInTheDocument();
  expect(screen.getByText(/mallory · 3\.0 MiB/)).toBeInTheDocument();
  await act(async () => void fireEvent.click(screen.getByRole("button", { name: "Delete" })));
  const dialog = await screen.findByRole("dialog");
  await act(async () => void fireEvent.click(within(dialog).getByRole("button", { name: "Delete" })));
  expect(api.deletePicture).toHaveBeenCalledWith("acme/web", "att_1");
  expect(screen.queryByText("spam.png")).not.toBeInTheDocument();
});
