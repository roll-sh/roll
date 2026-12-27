import { useEffect, useRef, useState } from "react";
import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import type { AnyRouter } from "@tanstack/react-router";
import { beforeEach, expect, it, vi } from "vitest";
import type { WorkspaceProject } from "@/lib/workspace-api";
import type { KindPage, PageCard } from "./page";

/** Stands for a kind's page: `form` is one that opens with a field to type in. */
const shows = { form: false, broken: false, key: false, contents: false };
function Form() {
  const field = useRef<HTMLInputElement>(null);
  useEffect(() => field.current!.focus(), []);
  return <input aria-label="Paste a .env" ref={field} />;
}
/** A part that opens what's stored, for who may. */
function Stored({ may }: { may: boolean }) {
  const [open, set] = useState(false);
  return may ? open ? <p>order 1042</p> : <button onClick={() => set(true)}>Show messages</button> : <p>Not yours</p>;
}
const Page: KindPage["Page"] = ({ card, can }) => {
  if (shows.contents) return <Stored may={can.contents} />;
  if (shows.broken) throw new TypeError("Cannot read properties of undefined (reading 'value')");
  return shows.form ? <Form /> : <p className={shows.key ? "fl-made" : undefined}>{card.name}</p>;
};
const fake: KindPage = { Page };
vi.mock("./page", async (orig) => ({ ...(await orig<typeof import("./page")>()), opensPage: () => true, loadPage: async () => fake, comes: async () => fake, pageOf: () => fake }));

vi.mock("@/components/error-page", async (orig) => ({
  ...(await orig<typeof import("@/components/error-page")>()),
  ErrorPanel: ({ onRetry }: { onRetry: () => void }) => (
    <p role="alert">
      This page didn&apos;t load <button onClick={onRetry}>Try again</button>
    </p>
  ),
}));
const router = { history: { location: window.location, subscribe: () => () => {} }, _scroll: { n: true } } as unknown as AnyRouter;

const { Address } = await import("./address");
const { ResourcePages } = await import("./pages");

const card = { key: "secrets", kind: "secrets", ref: "prj_shop", name: "Secrets" } as PageCard;
const cards = new Map([[card.key, card]]);
const project = { id: "prj_shop", name: "shop", resources: [] as unknown[] } as WorkspaceProject;

/** A canvas with one card, its page drawn out of sight as it is once somebody pointed at it. */
async function canvas() {
  history.replaceState(null, "", "/dashboard/projects/prj_shop");
  const address = new Address(router);
  draw(address);
  const button = document.querySelector<HTMLElement>("[data-card-key]")!;
  button.focus();
  fireEvent.pointerOver(button);
  await waitFor(() => expect(page()?.querySelector("input, p")).toBeInTheDocument());
  return { address, button };
}
const draw = (address: InstanceType<typeof Address>) =>
  render(
    <div>
      <header>
        <button>People</button>
      </header>
      <main>
        <div data-canvas>
          <button data-card-key={card.key}>Secrets</button>
        </div>
        <ResourcePages address={address} project={project} cards={cards} />
      </main>
    </div>,
  );
const page = () => document.querySelector(".rp-page");

beforeEach(() => {
  window.matchMedia = ((query: string) => ({ matches: query.includes("reduce"), media: query, addEventListener: () => {}, removeEventListener: () => {} })) as unknown as typeof window.matchMedia;
});

it("takes the keyboard into the page and back to its card, and out of the bar the page covers", async () => {
  shows.form = false;
  const { address, button } = await canvas();
  const bar = document.querySelector("header")!;
  bar.querySelector("button")!.focus();
  address.open(card.key);
  await waitFor(() => expect(page()).toHaveFocus());
  expect(bar).toHaveAttribute("inert");
  address.close();
  await waitFor(() => expect(button).toHaveFocus());
  expect(bar).not.toHaveAttribute("inert");
  // Opened from the card's menu, which has it until it has faded out.
  render(<div role="menu"><button>Logs</button></div>);
  screen.getByText("Logs").focus();
  address.open(card.key);
  await waitFor(() => expect(page()).toHaveFocus());
});

it("leaves it to a form the page opens with, so a paste goes there", async () => {
  shows.form = true;
  const { address } = await canvas();
  // Until it's open it can't have what somebody types on the page they're at.
  expect(page()).toHaveAttribute("inert");
  address.open(card.key);
  await waitFor(() => expect(page()?.querySelector("input")).toHaveFocus());
  expect(page()).not.toHaveAttribute("inert");
  // After the page has settled too.
  await new Promise((r) => setTimeout(r, 50));
  expect(page()?.querySelector("input")).toHaveFocus();
});

it("doesn't throw a new key away with one Escape", async () => {
  Object.assign(shows, { form: false, key: true });
  const { address } = await canvas();
  address.open(card.key);
  await waitFor(() => expect(page()).toHaveFocus());
  fireEvent.keyDown(document.body, { key: "Escape" });
  expect(address.search).toContain(card.key);
  fireEvent.keyDown(window, { key: "Escape" });
  expect(address.search).not.toContain(card.key);
  shows.key = false;
});

it("keeps a page that breaks to itself: the canvas stands, and its own page says so", async () => {
  vi.spyOn(console, "error").mockImplementation(() => {});
  Object.assign(shows, { form: false, broken: true });
  history.replaceState(null, "", "/dashboard/projects/prj_shop?card=" + card.key);
  const address = new Address(router);
  draw(address);
  expect(await screen.findByRole("alert")).toHaveTextContent("This page didn't load");
  expect(document.querySelector("[data-card-key]")).toBeInTheDocument();
  shows.broken = false;
  fireEvent.click(screen.getByRole("button", { name: "Try again" }));
  expect(await screen.findByText("Secrets", { selector: "p" })).toBeInTheDocument();
});

it("lets go of a card that goes away while its page closes, so it doesn't open by itself when it's back", async () => {
  Object.assign(shows, { form: false, broken: false });
  window.matchMedia = ((media: string) => ({ matches: false, media, addEventListener: () => {}, removeEventListener: () => {} })) as unknown as typeof window.matchMedia;
  history.replaceState(null, "", "/dashboard/projects/prj_shop?card=" + card.key);
  const address = new Address(router);
  const at = (now: typeof cards) => (
    <main>
      <div data-canvas>{now.size > 0 && <button data-card-key={card.key}>Secrets</button>}</div>
      <ResourcePages address={address} project={project} cards={now} />
    </main>
  );
  const { rerender } = render(at(cards));
  await waitFor(() => expect(page()).not.toHaveAttribute("data-off"));
  rerender(at(new Map()));
  act(() => address.close());
  await waitFor(() => expect(page()).toBeNull());
  rerender(at(cards));
  await waitFor(() => expect(page()).toBeInTheDocument());
  expect(page()).toHaveAttribute("data-off");
});

it("closes what was opened when the right to it goes, and doesn't open it by itself when that's back", async () => {
  Object.assign(shows, { form: false, broken: false, contents: true });
  history.replaceState(null, "", "/dashboard/projects/prj_shop?card=" + card.key);
  const at = (role: "admin" | "viewer") => (
    <main>
      <div data-canvas>
        <button data-card-key={card.key}>Secrets</button>
      </div>
      <ResourcePages address={address} project={{ ...project, role }} cards={cards} />
    </main>
  );
  const address = new Address(router);
  const { rerender } = render(at("admin"));
  fireEvent.click(await screen.findByRole("button", { name: "Show messages" }));
  expect(screen.getByText("order 1042")).toBeInTheDocument();
  rerender(at("viewer"));
  expect(await screen.findByText("Not yours")).toBeInTheDocument();
  rerender(at("admin"));
  expect(await screen.findByRole("button", { name: "Show messages" })).toBeInTheDocument();
  expect(screen.queryByText("order 1042")).toBeNull();
  shows.contents = false;
});
