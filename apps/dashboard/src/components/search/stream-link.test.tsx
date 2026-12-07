import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it, vi } from "vitest";
import type { SearchCluster } from "@/lib/search-api";
import { StreamLink } from "./stream-link";

const linkStream = vi.hoisted(() => vi.fn());
vi.mock("@/lib/search-api", async (orig) => {
  const real = await orig<typeof import("@/lib/search-api")>();
  return { ...real, searchApi: { ...real.searchApi, linkStream } };
});

const cluster = { id: "c1", name: "shop", url: "https://shop.search.example", flavor: "elasticsearch" } as unknown as SearchCluster;

it("links a stream's topic to an index named after it, and shows roll's refusal when the stream can't be read", async () => {
  const user = userEvent.setup();
  linkStream.mockRejectedValueOnce(new Error("reading stream [shop] needs read on it in roll streams"));
  const onCreated = vi.fn();
  render(<StreamLink cluster={cluster} onCreated={onCreated} />);
  await user.type(screen.getByLabelText("Stream"), "shop");
  await user.type(screen.getByLabelText("Topic"), "orders");
  await user.selectOptions(screen.getByLabelText("Document id from"), "key");
  await user.click(screen.getByRole("button", { name: /link/i }));
  expect(linkStream).toHaveBeenCalledWith("c1", { stream: "shop", topic: "orders", index_name: "content-orders", start: "earliest", id_from: "key" });
  expect(await screen.findByText(/needs read on it in roll streams/)).toBeInTheDocument();
  expect(onCreated).not.toHaveBeenCalled();

  linkStream.mockResolvedValueOnce({ id: "stream-x" });
  await user.click(screen.getByRole("button", { name: /link/i }));
  expect(onCreated).toHaveBeenCalledOnce();
});
