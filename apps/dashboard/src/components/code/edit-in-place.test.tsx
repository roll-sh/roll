import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it, vi } from "vitest";
import { EditableBody, EditableTitle } from "./edit-in-place";

/** An issue's title, edited where it's shown: a save that fails keeps what was typed and says why;
 *  one that works puts the title back. */
it("edits a title in place and keeps the text when the save fails", async () => {
  const save = vi.fn().mockRejectedValueOnce(new Error("403 only the repo's writers")).mockResolvedValueOnce(undefined);
  render(
    <EditableTitle value="Fix the login" canEdit onSave={save}>
      <h1>Fix the login</h1>
    </EditableTitle>,
  );
  await userEvent.click(screen.getByRole("button", { name: "Edit the title" }));
  const box = screen.getByLabelText("Title");
  await userEvent.clear(box);
  await userEvent.type(box, "Fix the login page{Enter}");
  expect(await screen.findByText("403 only the repo's writers")).toBeTruthy();
  expect((screen.getByLabelText("Title") as HTMLInputElement).value).toBe("Fix the login page");
  await userEvent.click(screen.getByRole("button", { name: "Save" }));
  expect(save).toHaveBeenLastCalledWith("Fix the login page");
  expect(await screen.findByRole("heading")).toBeTruthy();
});

/** Labels as typed: commas or spaces, no repeats, the server's bounds. */
it("reads labels as a person types them", async () => {
  const { parseLabels } = await import("./edit-in-place");
  expect(parseLabels(" bug, auth  bug,,ui ")).toEqual(["bug", "auth", "ui"]);
  expect(parseLabels(Array.from({ length: 25 }, (_, i) => `l${i}`).join(","))).toHaveLength(20);
});

/** A pull request with no description starts from the repo's template when its writer edits it
 *  (GitHub fills it when the pull request is opened); one that has words keeps them. */
it("starts an empty description from the repo's template", async () => {
  const save = vi.fn().mockResolvedValue(undefined);
  const template = vi.fn().mockResolvedValue("## Summary\n\n## Testing\n");
  const { rerender } = render(<EditableBody value="" canEdit onSave={save} template={template} />);
  await userEvent.click(screen.getByRole("button", { name: "Edit the description" }));
  await screen.findByText(/from the repo's template/);
  expect((screen.getByLabelText("Description") as HTMLTextAreaElement).value).toBe("## Summary\n\n## Testing\n");
  await userEvent.click(screen.getByRole("button", { name: "Save" }));
  expect(save).toHaveBeenCalledWith("## Summary\n\n## Testing\n");

  template.mockClear();
  rerender(<EditableBody value="Fixes the login" canEdit onSave={save} template={template} />);
  await userEvent.click(screen.getByRole("button", { name: "Edit the description" }));
  expect((screen.getByLabelText("Description") as HTMLTextAreaElement).value).toBe("Fixes the login");
  expect(template).not.toHaveBeenCalled();
});
