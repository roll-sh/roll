import { createFileRoute } from "@tanstack/react-router";
import { CodeRepos } from "@/components/code/repos";
import { codeShell } from "@/lib/code-shell";
import { pageHead } from "@/lib/head";

export const Route = createFileRoute("/dashboard/code/")({
  head: () => pageHead({ title: "Code" }),
  loader: () => codeShell.prefetch("/v1/code", "/v1/code/repos"),
  component: CodeRepos,
});
