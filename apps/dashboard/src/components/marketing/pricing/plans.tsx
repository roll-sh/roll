import type { ReactNode } from "react";
import { APPS_FREE_USD } from "@/lib/marketing";
import { FREE_SANDBOX_HOURS, PLANS, type Plan } from "@/lib/plans";
import { count, ENTERPRISE, LARGEST_TODAY, money, mostOn, power } from "@/lib/pricing";
import { FOCUS } from "../nav-panels";
import { Dots } from "./dots";

/** A size that breaks after its vCPUs and nowhere else. */
const unbroken = (size: [number, number]) => power(size).replace(/(\d) /g, "$1\u00a0");

const ROWS: { what: string; of: (p: Plan) => ReactNode }[] = [
  { what: "You get back as usage", of: (p) => (p.usd ? money(p.usd) : `${FREE_SANDBOX_HOURS} hours of a sandbox, $${APPS_FREE_USD} of apps`) },
  { what: "Free disk for sleeping sandboxes", of: (p) => `${count(p.asleepGb)} GB` },
  { what: "Free CI minutes", of: (p) => count(p.ciMinutes) },
  { what: "CI jobs at once", of: (p) => (p.ciVcpus ? p.ciVcpus / 2 : "No limit") },
  { what: "Sandboxes in all", of: (p) => count(p.sandboxes) },
  { what: "Largest sandbox", of: (p) => unbroken(p.largest) },
  { what: "Largest dedicated one", of: (p) => (p.dedicated ? unbroken(p.dedicated) : "None") },
  { what: "Largest disk", of: (p) => `${p.disk} GB` },
  { what: "Spend cap, until you change it", of: (p) => (p.cap ? money(p.cap) : "Stops by itself") },
  { what: "The most a month costs with it", of: (p) => <b>{money(mostOn(p))}</b> },
];

/** The four plans beside each other, with every sandbox that may be awake at once as a dot. */
export function Plans() {
  return (
    <div id="plans" className="mt-12 scroll-mt-20 sm:mt-16">
      {/* On a phone a row's name is a line of its own, so the roles are said again: a table that isn't laid out as one loses them. */}
      <table role="table" className="ps-plans">
        <caption className="sr-only">What each plan costs a month and what it has</caption>
        <thead role="rowgroup">
          <tr role="row">
            <td role="cell" />
            {PLANS.map((p) => (
              <th key={p.id} role="columnheader" scope="col">
                <span className="ps-name">{p.name}</span>
                <span className="ps-usd">{money(p.usd)}</span>
                <span className="ps-per">a month</span>
              </th>
            ))}
          </tr>
        </thead>
        <tbody role="rowgroup">
          <tr role="row" className="ps-awake">
            <th role="rowheader" scope="row">Sandboxes awake at once</th>
            {PLANS.map((p) => (
              <td key={p.id} role="cell">
                <Dots n={p.awake} />
                {count(p.awake)}
              </td>
            ))}
          </tr>
          {ROWS.map(({ what, of }) => (
            <tr key={what} role="row">
              <th role="rowheader" scope="row">{what}</th>
              {PLANS.map((p) => <td key={p.id} role="cell">{of(p)}</td>)}
            </tr>
          ))}
        </tbody>
      </table>
      <p className="mt-6 max-w-[60rem] text-[14px] leading-relaxed text-pretty text-muted">
        {ENTERPRISE.text} Write to <a href={`mailto:${ENTERPRISE.mail}`} className={`rounded-sm text-fg underline underline-offset-4 ${FOCUS}`}>{ENTERPRISE.mail}</a>. A dedicated sandbox is a virtual machine of its own, and one with 64 GB needs a paid invoice first. {LARGEST_TODAY}
      </p>
    </div>
  );
}
