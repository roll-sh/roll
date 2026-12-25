import { useSyncExternalStore } from "react";
import { fireEvent, render, screen } from "@testing-library/react";
import type { AnyRouter } from "@tanstack/react-router";
import { expect, it, vi } from "vitest";
import { Address, askedOf, Here, usePageAddress } from "./address";
import { ResourcePage } from "./head";
import { OpenCard } from "./open";
import type { Can, PageCard } from "./page";

vi.mock("./face", () => ({ Face: () => null, colourOf: () => "red" }));
const router = { history: { location: window.location, subscribe: () => () => {} }, _scroll: { n: true } } as unknown as AnyRouter;
const can = { change: true, contents: true, in: () => can } as unknown as Can;
const open = { card: { key: "redis:rdb_1", kind: "redis", ref: "rdb_1", name: "cache" } as PageCard, project: { id: "prj_shop", name: "shop" } as never, can, usedBy: [], actions: [], close: () => {} };

function Overview() {
  const { go } = usePageAddress();
  return <button onClick={() => go({ place: "keys" })}>12 keys</button>;
}
function At({ address }: { address: Address }) {
  const search = useSyncExternalStore(address.subscribe, address.get, address.get);
  return (
    <Here value={{ address, search }}>
      <OpenCard value={open}>
        <ResourcePage places={{ overview: <Overview />, keys: <button>cart:1</button> }} />
      </OpenCard>
    </Here>
  );
}

it("takes the keyboard along to another place and back to what was pressed, and leaves it on a tab, which is said", () => {
  history.replaceState(null, "", "/dashboard/projects/prj_shop?card=redis:rdb_1");
  const address = new Address(router);
  render(<At address={address} />);
  const pressed = screen.getByRole("button", { name: "12 keys" });
  pressed.focus();
  fireEvent.click(pressed);
  expect(askedOf(address.get()).place).toBe("keys");
  expect(screen.getByRole("group", { name: "Keys" })).toHaveFocus();

  const tab = screen.getByRole("link", { name: "Overview" });
  fireEvent.click(tab);
  expect(pressed).toHaveFocus();

  const keys = screen.getByRole("link", { name: "Keys" });
  keys.focus();
  fireEvent.click(keys);
  expect(keys).toHaveFocus();
  expect(screen.getByRole("status")).toHaveTextContent("Keys");
});
