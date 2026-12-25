import { useMemo } from "react";
import type { Analytics } from "@/lib/apps-api";
import { formatCount } from "@/lib/format-count";
import { as, Chart, type Reading } from "../chart";
import { Say } from "../states";
import type { Desk } from "./desk";
import { countryName, visitsOf } from "./figures";
import { Rank } from "./figures-parts";
import type { Figures } from "./figures-read";

const READINGS: readonly Reading[] = [
  { key: "visitors", name: "Visitors", ...as.count, whole: true },
  { key: "views", name: "Pages opened", ...as.count, whole: true },
];
const KINDS: Record<string, string> = { mobile: "Phone", tablet: "Tablet", desktop: "Computer", bot: "Bot" };
/** Who came, what they opened, and where from. Counted from its requests, without a cookie or an address. */
export function Visitors({ desk, figures, seen }: { desk: Desk; figures: Figures; seen: Analytics }) {
  const { asked, go } = desk;
  const series = useMemo(() => visitsOf(seen), [seen]);
  if (!seen.page_views) return <Say title="Nobody opened a page">Pages count when a browser opens them. Requests from other apps don&apos;t.</Say>;
  const { browsers = [], os = [], classes = [] } = seen.devices ?? {};
  return (
    <>
      <Chart of={{ ...figures.visitors, value: series }} readings={READINGS} metric={asked.metric} pick={(metric) => go({ metric }, true)} />
      <div className="an-ranks">
        <Rank title="Pages" all={seen.pages.map((p) => ({ key: p.path, name: p.path, n: p.views, title: `${formatCount(p.visitors)} visitors` }))} few={8} />
        <Rank title="Where they came from" all={seen.referrers.map((r) => ({ key: r.host, name: r.host, n: r.views }))} few={8} none="No other site sent anybody." />
        <Rank title="Countries" all={seen.countries.map((c) => ({ key: c.country, name: countryName(c.country), n: c.views }))} few={8} none="Its address doesn't say which country." />
        <Rank title="Devices" all={classes.map((c) => ({ key: c.class, name: KINDS[c.class] ?? c.class, n: c.views }))} />
        <Rank title="Browsers" all={browsers.map((b) => ({ key: b.browser, name: b.browser, n: b.views }))} />
        <Rank title="Systems" all={os.map((o) => ({ key: o.os, name: o.os, n: o.views }))} />
        <Rank title="Campaigns" all={(seen.campaigns ?? []).map((c) => ({ key: [c.source, c.medium, c.campaign].join(" "), name: [c.campaign || c.source, c.campaign && c.source].filter(Boolean).join(", "), n: c.views, title: [c.source, c.medium, c.campaign].filter(Boolean).join(" / ") }))} />
        {(seen.events ?? []).map((e) => {
          const [[prop, values] = [undefined, []]] = Object.entries(e.props);
          return (
            <Rank key={e.name} title={e.name.replace(/[_-]+/g, " ")} all={values.map((v) => ({ key: v.value, name: v.value, n: v.count }))} few={4} none="Nothing was sent with it.">
              <p className="an-times">
                {formatCount(e.count)} {e.count === 1 ? "time" : "times"}
                {prop && `, by ${prop}`}
              </p>
            </Rank>
          );
        })}
      </div>
      {seen.cut && <p className="ap-none">So many people came that only the newest requests are counted.</p>}
    </>
  );
}
