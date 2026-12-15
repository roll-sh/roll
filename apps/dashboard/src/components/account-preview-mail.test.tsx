import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import * as mail from "@/lib/previews-mail";
import { PreviewMail } from "./account";

it("a person's failed-preview mail shows as it is and toggles", async () => {
  vi.spyOn(mail, "myMail").mockResolvedValue({ note_mail: "threads", preview_mail: true });
  const put = vi.spyOn(mail, "setMyMail").mockResolvedValue({ note_mail: "threads", preview_mail: false });
  render(<PreviewMail />);
  const failed = await screen.findByRole("switch", { name: /Failed previews/ });
  await waitFor(() => expect(failed.getAttribute("aria-checked")).toBe("true"));
  fireEvent.click(failed);
  expect(put).toHaveBeenCalledWith({ preview_mail: false });
  await waitFor(() => expect(failed.getAttribute("aria-checked")).toBe("false"));
  expect(screen.getByRole("radio", { name: "Threads and mentions" }).getAttribute("aria-checked")).toBe("true");
});
