import { createFileRoute } from "@tanstack/react-router";
import { AllStorage, type Asks } from "@/components/storage/all";
import { pageHead } from "@/lib/head";

const one = <T extends string>(v: unknown, of: readonly T[]) => of.find((x) => x === v);

export const Route = createFileRoute("/dashboard/storage/-/all")({
  head: () => pageHead({ title: "All of storage" }),
  validateSearch: (q: Record<string, unknown>): Asks => ({ range: one(q.range, ["7d", "90d"]), metric: one(q.metric, ["usd", "reads", "writes", "out"]), by: one(q.by, ["grew", "usd"]), open: q.open ? 1 : undefined, key: typeof q.key === "string" ? q.key : undefined, damaged: typeof q.damaged === "string" ? q.damaged : undefined }),
  component: AllStorage,
});
