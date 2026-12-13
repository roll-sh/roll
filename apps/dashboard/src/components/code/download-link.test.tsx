import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";

vi.mock("@/lib/code-token", async (orig) => ({ ...(await orig()), getToken: () => "rlc_test" }));
const { DownloadLink } = await import("./download-link");

const URL_ = "http://api.test/v1/code/repos/acme/secret/archive/v1.0.0.zip";

afterEach(() => {
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

describe("a download of a private repo's file", () => {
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

  it("goes straight to the file the person picked where the browser can write one as it comes", async () => {
    vi.spyOn(globalThis, "fetch").mockResolvedValue(new Response("release bytes", { headers: { "content-length": "13" } }));
    URL.createObjectURL = vi.fn(() => "blob:x");
    const written: string[] = [];
    let closed = false;
    const file = new WritableStream<Uint8Array>({
      write: (chunk) => void written.push(new TextDecoder().decode(chunk)),
      close: () => void (closed = true),
    });
    const picked = vi.fn(async (_: { suggestedName?: string }) => ({ createWritable: async () => file }));
    vi.stubGlobal("showSaveFilePicker", picked);
    render(<DownloadLink href="http://api.test/v1/code/repos/acme/secret/releases/download/v1.0.0/tool.zip" open={false}>tool.zip</DownloadLink>);
    await userEvent.click(screen.getByText("tool.zip"));
    await vi.waitFor(() => expect(closed).toBe(true));
    expect(picked).toHaveBeenCalledWith({ suggestedName: "tool.zip" });
    expect(written.join("")).toBe("release bytes");
    // Never held whole in memory.
    expect(URL.createObjectURL).not.toHaveBeenCalled();
  });

  it("makes no file for a download the server refuses", async () => {
    vi.spyOn(globalThis, "fetch").mockResolvedValue(new Response(JSON.stringify({ error: "release file gone.zip" }), { status: 404 }));
    const picked = vi.fn();
    vi.stubGlobal("showSaveFilePicker", picked);
    render(<DownloadLink href="http://api.test/v1/code/repos/acme/secret/releases/download/v1.0.0/gone.zip" open={false}>gone.zip</DownloadLink>);
    await userEvent.click(screen.getByText("gone.zip"));
    await vi.waitFor(() => expect(screen.getByText("gone.zip").closest("a")).not.toHaveAttribute("aria-busy"));
    expect(picked).not.toHaveBeenCalled();
  });

  it("stays a plain link on a public repo", async () => {
    const fetched = vi.spyOn(globalThis, "fetch");
    render(<DownloadLink href={URL_} open>Source code (zip)</DownloadLink>);
    expect(screen.getByText("Source code (zip)").closest("a")).toHaveAttribute("href", URL_);
    expect(fetched).not.toHaveBeenCalled();
  });
});
