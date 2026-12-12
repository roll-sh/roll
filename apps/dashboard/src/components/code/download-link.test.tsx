import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";

vi.mock("@/lib/code-token", async (orig) => ({ ...(await orig()), getToken: () => "rlc_test" }));
const { DownloadLink } = await import("./download-link");

const URL_ = "http://api.test/v1/code/repos/acme/secret/archive/v1.0.0.zip";

afterEach(() => vi.restoreAllMocks());

describe("a download of a private repo's archive", () => {
  it("is fetched with the browser's token and saved, as a plain link can't carry it", async () => {
    const fetched = vi.spyOn(globalThis, "fetch").mockResolvedValue(new Response("zip bytes", { headers: { "content-disposition": 'attachment; filename="secret-v1.0.0.zip"' } }));
    URL.createObjectURL = vi.fn(() => "blob:x");
    URL.revokeObjectURL = vi.fn();
    const saved: string[] = [];
    vi.spyOn(HTMLAnchorElement.prototype, "click").mockImplementation(function (this: HTMLAnchorElement) {
      saved.push(this.download);
    });
    render(<DownloadLink href={URL_} open={false}>Source code (zip)</DownloadLink>);
    await userEvent.click(screen.getByText("Source code (zip)"));
    await vi.waitFor(() => expect(saved).toEqual(["secret-v1.0.0.zip"]));
    expect(fetched).toHaveBeenCalledWith(URL_, { headers: { authorization: "Bearer rlc_test" } });
  });

  it("stays a plain link on a public repo", async () => {
    const fetched = vi.spyOn(globalThis, "fetch");
    render(<DownloadLink href={URL_} open>Source code (zip)</DownloadLink>);
    expect(screen.getByText("Source code (zip)").closest("a")).toHaveAttribute("href", URL_);
    expect(fetched).not.toHaveBeenCalled();
  });
});
