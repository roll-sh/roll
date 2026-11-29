import { createFileRoute } from "@tanstack/react-router";
import { CodeRepos } from "@/components/code/repos";
import { codeApi } from "@/lib/code-api";
import { pageHead } from "@/lib/head";

export const Route = createFileRoute("/dashboard/code/")({
  head: () => pageHead({ title: "Code" }),
  loader: () => codeApi.prefetch("/v1/code", "/v1/code/repos"),
  component: CodeRepos,
});
