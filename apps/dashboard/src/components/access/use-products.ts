import { accessApi, PRODUCTS, type Catalog } from "@/lib/access-api";
import { useKnown } from "@/lib/known";

/** The products a rule can name here ("*" first): the ones this roll runs, every one until it says. */
export function useProducts(): string[] {
  const { value } = useKnown<Catalog>("/v1/access/catalog", { read: accessApi.catalog });
  return value ? PRODUCTS.filter((p) => p === "*" || value.products.includes(p)) : PRODUCTS;
}
