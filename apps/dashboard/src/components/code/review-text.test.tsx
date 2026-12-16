import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { useState } from "react";
import { describe, expect, it, vi } from "vitest";
import { mentionable } from "@/test/bots";

const bots = vi.hoisted(() => ({ mentionable: vi.fn() }));
vi.mock("@/lib/bots-api", async (orig) => ({ ...(await orig()), viewerBots: bots }));

const { MentionTextarea } = await import("@/components/bots/mention-list");
const { ReviewTextBox, ReviewTextarea } = await import("./review-text");

function Box({ page }: { page: boolean }) {
  const [v, setV] = useState("");
  const area = <ReviewTextarea value={v} onValue={setV} aria-label="Reply" />;
  return page ? <ReviewTextBox.Provider value={(p) => <MentionTextarea {...p} repo="acme/web" peopleOnly />}>{area}</ReviewTextBox.Provider> : area;
}

describe("ReviewTextarea", () => {
  it("mentions people (no bots) where the page gives its box", async () => {
    bots.mentionable.mockResolvedValue([mentionable({ kind: "person", name: "ada", display_name: "Ada", id: "ada" }), mentionable({ name: "rev", display_name: "Rev", id: "bot_rev", owner: "acme" })]);
    render(<Box page />);
    await userEvent.type(screen.getByLabelText("Reply"), "thanks @a");
    await waitFor(() => expect(screen.getByRole("option", { name: /Ada/ })).toBeTruthy());
    expect(screen.queryByRole("option", { name: /Rev/ })).toBeNull();
    await userEvent.keyboard("{Enter}");
    expect((screen.getByLabelText("Reply") as HTMLTextAreaElement).value).toBe("thanks @ada ");
  });

  it("is a plain textarea without the page's box", async () => {
    bots.mentionable.mockClear();
    render(<Box page={false} />);
    await userEvent.type(screen.getByLabelText("Reply"), "@a");
    expect(screen.queryByRole("listbox")).toBeNull();
    expect(bots.mentionable).not.toHaveBeenCalled();
  });
});
