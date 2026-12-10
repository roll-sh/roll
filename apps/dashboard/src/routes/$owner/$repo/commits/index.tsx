import { createFileRoute, redirect } from "@tanstack/react-router";

/** `…/commits` with no branch: the default branch's history, as GitHub's is (the tabs link there). */
export const Route = createFileRoute("/$owner/$repo/commits/")({
  beforeLoad: ({ context, params }) => {
    throw redirect({ to: "/$owner/$repo/commits/$rev", params: { ...params, rev: context.repo.default_branch }, replace: true });
  },
});
