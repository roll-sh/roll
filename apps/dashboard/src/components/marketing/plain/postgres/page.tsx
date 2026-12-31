import { productBySlug } from "@/lib/marketing";
import { ProductRelated } from "../../product-page";
import { Ending, Heads, Look, Opening, PlainPage } from "../kit";
import { Connect } from "./connect";
import { Loose } from "./loose";
import { Week } from "./week";

const p = productBySlug("postgres")!;

/** The Postgres page: bots let loose on copies of a shop's database while the real one goes on selling socks. */
export function PostgresPage() {
  return (
    <PlainPage colour="var(--kind-postgres)">
      <Opening
        title="Give every bot its own Postgres."
        lede="A copy has all of your data and an address of its own. Whatever a bot does to it, your real database never notices."
        note={p.status}
      >
        <Loose />
      </Opening>
      <Week />
      <Look shot="postgres" title="See how busy it is, and every copy of it." />
      <Connect />
      <ProductRelated p={p} />
      <Ending title={"Go on. It’s\u00a0only a\u00a0copy."}>
        <Heads />
      </Ending>
    </PlainPage>
  );
}
