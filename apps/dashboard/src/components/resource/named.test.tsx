import { useSyncExternalStore, type ReactNode } from "react";
import { Cable, ScrollText } from "lucide-react";
import { fireEvent, render, screen, within } from "@testing-library/react";
import type { AnyRouter } from "@tanstack/react-router";
import { expect, it } from "vitest";
import { Address, askedOf, Here } from "./address";
import { PlaceBody, PlaceTitle, PlaceTools } from "./named";

const router = { history: { location: window.location, subscribe: () => () => {} }, _scroll: { n: true } } as unknown as AnyRouter;

function At({ address, children }: { address: Address; children: ReactNode }) {
  const search = useSyncExternalStore(address.subscribe, address.get, address.get);
  return <Here value={{ address, search }}>{children}</Here>;
}
const tools = (
  <PlaceTools of={<button>Production</button>}>
    <button>Add a source</button>
  </PlaceTools>
);

it("writes a place's name where no tab does, with its buttons in the same line and the way back from what's opened", () => {
  history.replaceState(null, "", "/dashboard/projects/prj_shop?card=secrets&place=sources&item=new-postgres");
  const address = new Address(router);
  const { rerender } = render(
    <At address={address}>
      <PlaceBody place={{ id: "sources", name: "Sources", icon: Cable, more: true }}>
        {tools}
        <PlaceTitle>Postgres</PlaceTitle>
      </PlaceBody>
    </At>,
  );
  const line = within(screen.getByRole("banner", { hidden: true }));
  expect(line.getAllByRole("heading", { level: 1, hidden: true }).map((h) => h.textContent)).toEqual(["Sources", "Postgres"]);
  expect(line.getByRole("button", { name: "Add a source" })).toBeInTheDocument();
  expect(line.getByRole("button", { name: "Production" })).toBeInTheDocument();
  fireEvent.click(line.getByRole("button", { name: "Sources" }));
  expect(askedOf(address.get()).item).toBeUndefined();

  rerender(
    <At address={address}>
      <PlaceBody place={{ id: "logs", name: "Logs", icon: ScrollText }}>{tools}</PlaceBody>
    </At>,
  );
  expect(screen.queryByRole("heading")).toBeNull();
  expect(screen.getByRole("button", { name: "Add a source" }).closest(".rp-body")).not.toBeNull();
});
