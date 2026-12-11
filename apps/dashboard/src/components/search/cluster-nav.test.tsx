import { fireEvent, render, screen } from "@testing-library/react";
import { expect, it } from "vitest";
import type { SearchCluster } from "@/lib/search-api";
import { ClusterNav, groupOf, TABS, useClusterTab, type ClusterUse } from "./cluster-nav";

const cluster = { id: "srch_1", name: "shop", flavor: "elasticsearch", branches: [] } as unknown as SearchCluster;

function Page({ use }: { use: ClusterUse }) {
  const [tab, setTab] = useClusterTab(cluster.id);
  return <ClusterNav cluster={cluster} tab={tab} use={use} onTab={setTab} />;
}

const open = () => screen.getByRole("navigation", { name: "Cluster sections" }).querySelector("[aria-current=page]")?.textContent;

it("opens the tab a link names, and reaches every tab through its group whatever the cluster is for", () => {
  // The app logs page's Discover link: a view after the tab's name.
  window.history.replaceState(null, "", "/dashboard/search/srch_1#discover?view=logs-roll.apps-*&live=1");
  const { unmount } = render(<Page use="search" />);
  expect(open()).toBe("discover");
  expect(screen.getByRole("button", { name: "Logs" }).getAttribute("aria-current")).toBe("true");
  unmount();

  for (const use of ["search", "logs", "site", "app"] as const) {
    window.history.replaceState(null, "", "/dashboard/search/srch_1#performance");
    const { unmount } = render(<Page use={use} />);
    expect(open()).toBe("performance");
    for (const t of TABS) {
      const group = groupOf(t);
      fireEvent.click(screen.getByRole("button", { name: group[0].toUpperCase() + group.slice(1) }));
      if (t !== "overview") fireEvent.click(screen.getByRole("button", { name: t }));
      expect(window.location.hash).toBe(t === "overview" ? "" : `#${t}`);
      if (t !== "overview") expect(open()).toBe(t);
    }
    unmount();
  }
});
