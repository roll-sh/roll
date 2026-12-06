import { createFileRoute, notFound } from "@tanstack/react-router";
import { Download } from "lucide-react";
import type { ReactNode } from "react";
import { Link } from "@/components/link";
import { Breadcrumbs } from "@/components/repo/breadcrumbs";
import { CodeLines } from "@/components/repo/code-lines";
import { KeysTarget } from "@/components/repo/finder";
import { blobHref } from "@/components/repo/paths";
import { RefPicker } from "@/components/repo/ref-picker";
import { LastChangeBar, Readme } from "@/components/repo/sections";
import { TableSkeleton } from "@/components/repo/table-skeleton";
import { codeApi } from "@/lib/code-api";
import { repoHead } from "@/lib/code-meta";
import { or404 } from "@/lib/public-pages";
import { MARKDOWN } from "@/lib/repo-read";
import { FileTree } from "@/components/repo/file-tree";
import { formatBytes } from "@/lib/roll-api";

/** One file: highlighted with line selection, rendered for markdown, shown for images. */
export const Route = createFileRoute("/$owner/$repo/blob/$rev/$")({
  loaderDeps: ({ search }) => ({ plain: search.plain === "1" }),
  loader: async ({ context: { repo }, params: { rev, _splat: path = "" }, deps: { plain } }) => {
    // A file needs a path: `/blob/<rev>` alone is nothing.
    if (!path) throw notFound();
    const data = await import("@/lib/repo-data");
    return or404(await data.blob(repo, rev, path, plain));
  },
  head: ({ match, params: { rev, _splat: path } }) => repoHead(match, `${path} at ${rev}`),
  component: BlobPage,
  pendingComponent: () => <TableSkeleton />,
});

function BlobPage() {
  const { repo: r } = Route.useRouteContext();
  const { rev, _splat: path = "" } = Route.useParams();
  return (
    <div className="flex gap-6">
      <FileTree repo={r.full_name} rev={rev} path={path} dir={false} />
      <div className="min-w-0 flex-1 space-y-4">
        <div className="sticky top-16 z-10 -mx-1 flex flex-wrap items-center gap-3 bg-bg/90 px-1 py-2.5 backdrop-blur">
          <RefPicker repo={r.full_name} rev={rev} kind="blob" path={path} />
          <Breadcrumbs repo={r.full_name} rev={rev} path={path} />
        </div>
        <File repo={r.full_name} rev={rev} path={path} />
      </div>
    </div>
  );
}

function File({ repo, rev, path }: { repo: string; rev: string; path: string }) {
  const { changeset, last, now, size, view } = Route.useLoaderData();
  const permalink = changeset ? blobHref(repo, changeset, path) : null;
  const raw = codeApi.blobUrl(repo, changeset ?? rev, path);

  const rawLink = (
    <a href={raw} className="inline-flex items-center gap-1.5 rounded-md px-2 py-1 text-[12px] text-subtle transition hover:bg-panel-2 hover:text-fg">
      <Download className="size-3.5" /> Raw
    </a>
  );
  const frame = (info: ReactNode) => (
    <section className="overflow-hidden rounded-xl border border-line bg-panel">
      <KeysTarget rev={rev} permalink={permalink} />
      <LastChangeBar repo={repo} rev={rev} path={path} last={last} now={now} />
      <div className="flex items-center gap-1 border-b border-line px-3 py-1.5">
        <div className="mr-auto pl-1 font-mono text-[11px] text-subtle">{info}</div>
        {rawLink}
      </div>
    </section>
  );

  if (view.kind === "image") {
    return (
      <>
        {frame(formatBytes(size))}
        <div className="grid place-items-center rounded-xl border border-line bg-panel p-8">
          {/* User content from the API. */}
          <img src={raw} alt={path} className="max-h-[70vh] max-w-full" />
        </div>
      </>
    );
  }
  if (view.kind === "binary" || view.kind === "large") {
    const binary = view.kind === "binary";
    return (
      <>
        {frame(`${binary ? "binary" : "large file"} · ${formatBytes(size)}`)}
        <p className="rounded-xl border border-line bg-panel px-5 py-10 text-center text-[13px] text-subtle">
          {binary ? "Binary file" : "This file is too large to show"} —{" "}
          <a href={raw} className="text-accent hover:underline">
            download it
          </a>
          .
        </p>
      </>
    );
  }

  const { lines, lang, highlighted } = view.info;
  const info = (
    <>
      {lines.toLocaleString("en-US")} lines · {formatBytes(size)}
      {lang && <> · {lang}</>}
      {!highlighted && " · not highlighted"}
    </>
  );

  if (view.kind === "markdown") {
    return (
      <section className="overflow-hidden rounded-xl border border-line bg-panel">
        <KeysTarget rev={rev} permalink={permalink} />
        <LastChangeBar repo={repo} rev={rev} path={path} last={last} now={now} />
        <div className="flex items-center gap-1 border-b border-line px-3 py-1.5">
          <div className="mr-auto pl-1 font-mono text-[11px] text-subtle">{info}</div>
          <ViewToggle preview />
          {rawLink}
        </div>
        {view.doc && <Readme doc={view.doc} bare />}
      </section>
    );
  }

  return (
    <section className="overflow-hidden rounded-xl border border-line bg-panel">
      <KeysTarget rev={rev} permalink={permalink} />
      <LastChangeBar repo={repo} rev={rev} path={path} last={last} now={now} />
      <CodeLines
        tokens={view.tokens}
        text={view.text}
        permalink={permalink}
        info={info}
        blame={{ repo, rev: changeset ?? rev, path }}
        actions={
          <>
            {MARKDOWN.test(path) && <ViewToggle preview={false} />}
            {rawLink}
          </>
        }
      />
    </section>
  );
}

/** Preview / Code for markdown files, as links (`?plain=1`). */
function ViewToggle({ preview }: { preview: boolean }) {
  const cls = (on: boolean) => `rounded-md px-2 py-0.5 text-[12px] transition ${on ? "bg-panel-2 text-fg" : "text-subtle hover:text-fg"}`;
  return (
    <span className="mr-1 flex rounded-lg border border-line p-0.5">
      <Link href="?" className={cls(preview)} replace resetScroll={false}>
        Preview
      </Link>
      <Link href="?plain=1" className={cls(!preview)} replace resetScroll={false}>
        Code
      </Link>
    </span>
  );
}
