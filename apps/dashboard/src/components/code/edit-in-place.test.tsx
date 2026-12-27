import { act, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it, vi } from "vitest";
import { EditableBody, EditableTitle } from "./edit-in-place";
import { IssueClose } from "./issue-close";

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

/** A slow template read belongs to the Edit that asked for it: it never lands on words typed and
 *  saved meanwhile, nor on a later Edit. */
it("drops a template that arrives after the description was written", async () => {
  let arrive: (t: string) => void = () => {};
  const template = vi.fn(() => new Promise<string | null>((r) => (arrive = r)));
  const save = vi.fn().mockResolvedValue(undefined);
  const { rerender } = render(<EditableBody value="" canEdit onSave={save} template={template} />);
  await userEvent.click(screen.getByRole("button", { name: "Edit the description" }));
  await userEvent.type(screen.getByLabelText("Description"), "Fixes #12");
  await userEvent.click(screen.getByRole("button", { name: "Save" }));
  rerender(<EditableBody value="Fixes #12" canEdit onSave={save} template={template} />);
  await userEvent.click(screen.getByRole("button", { name: "Edit the description" }));
  await act(async () => arrive("## Summary\n"));
  expect((screen.getByLabelText("Description") as HTMLTextAreaElement).value).toBe("Fixes #12");
  expect(screen.queryByText(/from the repo's template/)).toBeNull();
});

/** An issue closes the way it ended (GitHub's close reasons): completed, not planned, or a
 *  duplicate of another, whose number it asks for. */
it("closes an issue as completed, not planned or a duplicate", async () => {
  const onState = vi.fn().mockResolvedValue(undefined);
  const onDuplicate = vi.fn().mockResolvedValue(undefined);
  render(<IssueClose open onState={onState} onDuplicate={onDuplicate} />);
  const close = async (how: string) => {
    await userEvent.click(screen.getByRole("button", { name: "Close issue" }));
    await userEvent.click(await screen.findByRole("menuitem", { name: how }));
  };
  await close("Completed");
  expect(onState).toHaveBeenLastCalledWith("done");
  await close("Not planned");
  expect(onState).toHaveBeenLastCalledWith("closed");
  await close("Duplicate of…");
  expect(screen.getByRole("button", { name: "Close as duplicate" })).toBeDisabled();
  await userEvent.type(screen.getByLabelText("Duplicate of issue number"), "#12{Enter}");
  expect(onDuplicate).toHaveBeenCalledWith(12);
});
