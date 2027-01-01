import { ChevronDown } from "lucide-react";
import { BotAvatar } from "@/components/bots/bot-avatar";
import { Link } from "@/components/link";
import { ASLEEP_FREE_GB, productHref } from "@/lib/marketing";
import { ASLEEP_GB, cents, NOT_OPEN, PRICES, RATES, RATES_NOTE, SIZES } from "@/lib/pricing";
import { BOTS } from "../bots";
import { H2, WRAP } from "../layout";
import { FOCUS } from "../nav-panels";

const WHO = [BOTS.bit, BOTS.juno, BOTS.zed];

/** Every price: the sandboxes by size, then a line for each product, and the rates they're made of, folded. */
export function Prices() {
  return (
    <section id="prices" className="scroll-mt-16 border-t border-line">
      <div className={`${WRAP} py-20 sm:py-28`}>
        <h2 className={`${H2} max-w-[22ch]`}>A sandbox that never sleeps is {cents(SIZES[0].month)} a month.</h2>
        <p className="mt-5 max-w-[42rem] text-[16px] leading-relaxed text-pretty text-muted sm:text-[18px]">
          Most of them do sleep, and then you pay for the disk alone. That’s free up to {ASLEEP_FREE_GB[0].gb}&nbsp;GB on Free and {ASLEEP_FREE_GB[1].gb}&nbsp;GB on Pro, and {cents(ASLEEP_GB)} a GB a month past it.
        </p>
        <table role="table" className="ps-sizes">
          <caption className="sr-only">What a sandbox costs a month, by size</caption>
          <thead role="rowgroup">
            <tr role="row">
              <th role="columnheader" scope="col">Size</th>
              <th role="columnheader" scope="col">Awake in a 40-hour week</th>
              <th role="columnheader" scope="col">Awake all month</th>
              <th role="columnheader" scope="col">On a machine of its own, all month</th>
            </tr>
          </thead>
          <tbody role="rowgroup">
            {SIZES.map((s, i) => (
              <tr key={s.id} role="row">
                <th role="rowheader" scope="row">
                  <span aria-hidden style={{ width: 88 }}><BotAvatar owner="roll" handle={WHO[i].seed} avatar={{ kind: "generated", seed: WHO[i].seed, color: WHO[i].color }} size={[44, 64, 84][i]} state="working" activity="editing" /></span>
                  <span>{s.name}<small>{s.vcpus} vCPUs, {s.memory} GB of memory, {s.disk} GB of disk</small></span>
                </th>
                <td role="cell" data-of="40-hour week">{cents(s.work)}</td>
                <td role="cell" data-of="All month"><b>{cents(s.month)}</b></td>
                <td role="cell" data-of="Its own machine">{s.dedicated ? cents(s.dedicated) : "Not offered"}</td>
              </tr>
            ))}
          </tbody>
        </table>

        <h3 className="mt-20 text-2xl font-semibold tracking-[-0.04em] sm:mt-28 sm:text-3xl">Everything else</h3>
        <table role="table" className="ps-list">
          <caption className="sr-only">What each product costs</caption>
          <tbody role="rowgroup">
            {PRICES.map((p) => (
              <tr key={p.name} role="row">
                <th role="rowheader" scope="row">{p.slug ? <Link href={productHref(p.slug)} className={`rounded-sm hover:underline hover:underline-offset-4 ${FOCUS}`}>{p.name}</Link> : p.name}</th>
                <td role="cell">{p.price}</td>
                <td role="cell">{p.how}</td>
              </tr>
            ))}
          </tbody>
        </table>
        <p className="mt-6 text-[14px] leading-relaxed text-pretty text-muted">{NOT_OPEN} aren’t open yet, so they have no price here.</p>

        <details className="ps-rates">
          <summary className={FOCUS}>By the hour, the second and the gigabyte <ChevronDown aria-hidden className="size-4" strokeWidth={1.5} /></summary>
          <table>
            <caption className="sr-only">The rates every price is made of</caption>
            <tbody>
              {RATES.map((r) => <tr key={r.what}><th scope="row">{r.what}</th><td>{r.price}</td><td>{r.each}</td></tr>)}
            </tbody>
          </table>
          <p>{RATES_NOTE}</p>
        </details>
      </div>
    </section>
  );
}
