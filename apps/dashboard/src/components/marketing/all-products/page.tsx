import { Last } from "./last";
import { Needs } from "./needs";
import { Shelves } from "./shelves";
import "./all-products.css";

/** All products (docs/marketing.md, "The All products page"): the shelves, finding one by a need, and where to start. */
export function AllProductsPage() {
  return (
    <div className="al-page">
      <Shelves />
      <Needs />
      <Last />
    </div>
  );
}
