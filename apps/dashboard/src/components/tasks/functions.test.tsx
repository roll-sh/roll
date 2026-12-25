import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import { MarkStateProvider } from "@/components/mark-state";
import { FunctionsTab } from "./functions";
import { ActionsProvider } from "./ui";

/** A copy of an app (staging's) says the same id: adding it asks first, and only a yes moves it. */
it("asks before an app that's at another address moves", async () => {
  const sent: unknown[] = [];
  const json = (body: unknown, status = 200) => new Response(JSON.stringify(body), { status });
  vi.stubGlobal("fetch", async (url: string, init?: RequestInit) => {
    if (init?.method !== "POST") return json(url.includes("/runs") ? { items: [] } : []);
    const body = JSON.parse(String(init.body));
    sent.push(body);
    if (body.move) return json({ id: "shop", url: body.url, functions: [], synced_at: 0 });
    return json({ error: "shop is at another address", code: "app_elsewhere", id: "shop", from: "https://shop.example.com", to: "https://staging.example.com", functions: ["refund"], schedules: [{ function: "report", cron: "0 3 * * *" }] }, 409);
  });
  const asked = vi.spyOn(window, "confirm").mockReturnValue(false);
  render(
    <MarkStateProvider>
      <ActionsProvider>
        <FunctionsTab />
      </ActionsProvider>
    </MarkStateProvider>,
  );
  const url = "https://staging.example.com/api/roll";
  const field = screen.getByPlaceholderText<HTMLInputElement>("https://app.example.com/api/roll");
  fireEvent.change(field, { target: { value: url } });
  const add = () => act(async () => void fireEvent.click(screen.getByRole("button", { name: "Sync" })));

  await add();
  await waitFor(() => expect(asked).toHaveBeenCalledTimes(1));
  expect(asked.mock.calls[0]![0]).toBe("shop is at shop.example.com today. Move it to staging.example.com? Its functions run there from then on. These schedules go: report (0 3 * * *). These functions stop: refund.");
  expect([sent, field.value]).toEqual([[{ url, move: false }], url]);

  asked.mockReturnValue(true);
  await add();
  await waitFor(() => expect(sent).toEqual([{ url, move: false }, { url, move: false }, { url, move: true }]));
  await waitFor(() => expect(field.value).toBe(""));
});
