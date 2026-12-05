import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it, vi } from "vitest";
import type { SearchCluster } from "@/lib/search-api";
import { ImportPanel } from "./import";

const esRaw = vi.hoisted(() => vi.fn());
vi.mock("@/lib/search-api", async (orig) => ({ ...(await orig<typeof import("@/lib/search-api")>()), esRaw }));

const cluster = { id: "c1", name: "shop", flavor: "elasticsearch", max_body_mb: 100 } as unknown as SearchCluster;

it("previews a CSV file before sending anything, then indexes it in bulk under the ids picked, naming the documents refused", async () => {
  const user = userEvent.setup();
  const sent: { path: string; body?: string }[] = [];
  esRaw.mockImplementation(async (_id: string, _method: string, path: string, body?: string) => {
    sent.push({ path, body });
    const value = path.endsWith("/_bulk")
      ? { errors: true, items: [{ index: { status: 201 } }, { index: { status: 400, error: { type: "document_parsing_exception", reason: "price: not a number" } } }, { index: { status: 201 } }] }
      : {};
    return { value, text: JSON.stringify(value) };
  });
  const onImported = vi.fn();
  render(<ImportPanel cluster={cluster} existing={[]} onClose={vi.fn()} onImported={onImported} />);

  const file = new File(["id,name,price\n1,Lamp,19.5\n2,Desk,120\n3,Chair,45\n"], "Products.csv", { type: "text/csv" });
  await user.upload(screen.getByLabelText(/Drop a file, or choose one/), file);

  expect(await screen.findByText(/Products\.csv · .* · CSV/)).toBeInTheDocument();
  expect(screen.getByText("Desk")).toBeInTheDocument();
  expect(screen.getByRole("textbox", { name: "Index" })).toHaveValue("products");
  expect(screen.getByRole("combobox", { name: "Document id" })).toHaveValue("id");
  expect(screen.getByText(/A new index, created with the first batch/)).toBeInTheDocument();
  expect(sent).toEqual([]);

  await user.click(screen.getByRole("button", { name: "Import" }));
  const progress = await screen.findByText(/· done/);
  expect(progress).toHaveTextContent(/^2 indexed · 1 failed · .* · done$/);
  expect(sent.map((s) => s.path)).toEqual(["/products/_bulk", "/products/_refresh"]);
  const lines = sent[0].body!.trim().split("\n").map((l) => JSON.parse(l));
  expect(lines).toEqual([
    { index: { _id: "1" } }, { id: 1, name: "Lamp", price: 19.5 },
    { index: { _id: "2" } }, { id: 2, name: "Desk", price: 120 },
    { index: { _id: "3" } }, { id: 3, name: "Chair", price: 45 },
  ]);
  expect(screen.getByText("document 2: document_parsing_exception: price: not a number")).toBeInTheDocument();
  expect(onImported).toHaveBeenCalledWith("products");
});
