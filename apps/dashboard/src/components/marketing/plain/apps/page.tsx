import { productBySlug } from "@/lib/marketing";
import { ProductRelated } from "../../product-page";
import { Look, Opening, PlainPage } from "../kit";
import { Folder } from "./folder";
import { Name } from "./name";
import { Traffic } from "./traffic";
import { Versions } from "./versions";

/** The Apps page: a gelato shop's website in every version it's had, one of them a mistake. */
export function AppsPage() {
  return (
    <PlainPage colour="var(--fg)">
      <Opening
        title="Put it online. Take it back."
        lede="Run one command in your folder and your app has an address. If a version turns out wrong, the one before it is a click away."
      >
        <Versions />
      </Opening>
      <Folder />
      <Traffic />
      <Look at="middle" shot="service" title="Who came, and what you put online." />
      <ProductRelated p={productBySlug("apps")!} />
      <Name />
    </PlainPage>
  );
}
