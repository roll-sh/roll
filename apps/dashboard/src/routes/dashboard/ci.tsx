import { createFileRoute } from "@tanstack/react-router";
import { CiPage } from "@/components/ci/ci-page";
import { pageHead } from "@/lib/head";

/** GitHub Actions on roll's machines (docs/code/ci-actions.md): connect GitHub, pick a repository, merge. */
export const Route = createFileRoute("/dashboard/ci")({
  head: () => pageHead({ title: "CI" }),
  component: CiPage,
});
