import { render, screen } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import { workspaceApi, type Member } from "@/lib/workspace-api";
import { MentionText } from "./preview-mentions";

vi.mock("@/lib/workspace-api", async (orig) => {
  const real = await orig<typeof import("@/lib/workspace-api")>();
  return { ...real, workspaceApi: { ...real.workspaceApi, members: vi.fn() } };
});

const member = (handle: string, role: Member["role"]) => ({ project: "prj_1", user: `usr_${handle}`, handle, email: `${handle}@x.test`, role, environments: null }) as Member;

it("shows a mention as roll mails it: a member who opens previews, named by a member who does, even one who can't push; never by a guest, never a viewer", async () => {
  vi.mocked(workspaceApi.members).mockResolvedValue([member("ada", "developer"), member("bob", "developer"), member("vic", "viewer")]);
  const text = "@bob and @vic, look";
  // ada can't push to the repo (roll code counts her words outside), but she's on the project.
  const { container } = render(
    <>
      <p data-testid="ada">
        <MentionText text={text} project="prj_1" by="ada" />
      </p>
      <p data-testid="guest">
        <MentionText text={text} project="prj_1" by="guest:Ada" />
      </p>
    </>,
  );
  expect(await screen.findByText("@bob")).toHaveClass("text-accent");
  expect(container.querySelectorAll(".text-accent")).toHaveLength(1);
  expect(screen.getByTestId("guest")).toHaveTextContent(text);
  expect(screen.getByTestId("guest").querySelector(".text-accent")).toBeNull();
});
