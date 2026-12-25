import { act, fireEvent, render, screen, within } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import { Look, Looking } from "@/lib/known";
import { storageApi, type BucketKeys, type CreatedKey } from "@/lib/storage-api";
import type { Can } from "../page";
import { Connect, First } from "./connect";
import { BucketHere, type Known } from "./data";
import { KeyDesk } from "./keys";

const rights = { change: true, manage: true, contents: true };
const can: Can = { ...rights, anywhere: rights, ask: rights, in: () => can };
vi.mock("../address", async (all) => ({ ...(await all<object>()), usePageAddress: () => ({ asked: {}, go: () => {}, link: () => "" }) }));
vi.mock("../open", async (all) => ({ ...(await all<object>()), useOpenCard: () => ({ card: { ref: "assets", name: "assets" }, project: { id: "", resources: [] }, can }) }));

const bucket = { name: "assets", id: "b_1", url: "https://assets.s3.example", endpoint: "https://s3.example", region: "auto", branches: [], public_url: null } as unknown as Known;
const SECRET = "shown-this-once";

it("keeps a new key's secret on an empty bucket's page while Connect opens and closes, and lets go of it when the page is left", async () => {
  let keys: BucketKeys["keys"] = [];
  vi.spyOn(storageApi, "bucketKeys").mockImplementation(async () => ({ keys }) as BucketKeys);
  vi.spyOn(storageApi, "createBucketKey").mockImplementation(async (_, name) => {
    const key = { id: "k_1", name, created_at: 1 } as unknown as BucketKeys["keys"][number];
    keys = [key];
    return { ...key, secret_access_key: SECRET } as unknown as CreatedKey;
  });
  const look = new Look(true);
  const { container } = render(
    <Looking value={look}>
      <BucketHere value={{ main: bucket, bucket, again: async () => {} }}>
        <KeyDesk bucket="assets" known>
          <Connect />
          <First />
        </KeyDesk>
      </BucketHere>
    </Looking>,
  );
  const page = within(container);
  fireEvent.change(await page.findByLabelText("The key's name"), { target: { value: "mailer" } });
  fireEvent.click(page.getByRole("button", { name: "Make key" }));
  expect(await page.findByText("Copy it now. The secret isn't shown again.")).toBeInTheDocument();
  expect(container.querySelector("pre")).toHaveTextContent(SECRET);

  fireEvent.click(page.getByRole("button", { name: "Connect" }));
  expect((await screen.findByRole("dialog")).querySelector("pre")).toHaveTextContent(SECRET);
  fireEvent.click(within(screen.getByRole("dialog")).getByRole("button", { name: "Close" }));
  await vi.waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  expect(container.querySelector("pre")).toHaveTextContent(SECRET);

  act(() => look.set(false));
  expect(container).not.toHaveTextContent(SECRET);
});
