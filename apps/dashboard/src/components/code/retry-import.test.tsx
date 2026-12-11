import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { ApiError } from "@/lib/code-api";
import { api, resetApi } from "@/test/api";
import { repo } from "@/test/fixtures";
import { RetryImport } from "./retry-import";

vi.mock("@/lib/code-api", async (orig) => ({ ...(await orig<typeof import("@/lib/code-api")>()), ...(await import("@/test/api")).apiModule }));

/** A repo whose import from its host failed: Retry import starts it again, or says why it can't. */
describe("RetryImport", () => {
  beforeEach(resetApi);
  const failed = repo({ import: { state: "error", commits: 120, total: null, error: "reading fetched pack: pack unpacks to more than 2147483648 bytes" } });

  it("starts the import again and hands back the repo importing", async () => {
    const back = repo({ import: { state: "importing", commits: 120, total: null, error: null } });
    api.retryImport.mockResolvedValue(back);
    const done = vi.fn();
    render(<RetryImport repo={failed} onDone={done} className="" />);
    await userEvent.click(screen.getByRole("button", { name: "Retry import" }));
    await waitFor(() => expect(done).toHaveBeenCalledWith(back));
    expect(api.retryImport).toHaveBeenCalledWith("acme/web");
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("says why when it's refused", async () => {
    api.retryImport.mockRejectedValue(new ApiError("acme/web is disconnected from its host: connect it again first", 409, null));
    const done = vi.fn();
    render(<RetryImport repo={failed} onDone={done} className="" />);
    await userEvent.click(screen.getByRole("button", { name: "Retry import" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("disconnected from its host");
    expect(done).not.toHaveBeenCalled();
  });
});
