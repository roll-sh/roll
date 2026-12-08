import type { Repo } from "@/lib/code-api";
import { CopyBlock } from "./clone-box";

/** What to do with an empty repo: push what you have, start one, or land the first files without a checkout. */
export function QuickStart({ repo, apiUrl }: { repo: Repo; apiUrl: string }) {
  const existing = `git remote add origin ${repo.clone_url}
roll push`;
  const fresh = `roll clone ${repo.full_name} && cd ${repo.name}
echo "# ${repo.name}" > README.md
roll commit -m "First commit"
roll push`;
  const land = `roll land -R ${repo.full_name} -m "First commit" README.md`;
  return (
    <section className="overflow-hidden rounded-xl border border-line bg-panel">
      <div className="border-b border-line px-6 py-5">
        <h2 className="text-[17px] font-semibold tracking-[-0.03em]">This repository is empty</h2>
        <p className="mt-1 text-[13px] text-muted">Push an existing project, start a new one, or land the first files without a checkout.</p>
      </div>
      <div className="space-y-6 px-6 py-5">
        <div className="space-y-2">
          <h3 className="text-[13px] font-medium">Push an existing repository</h3>
          <CopyBlock text={existing} />
        </div>
        <div className="space-y-2">
          <h3 className="text-[13px] font-medium">Start from scratch</h3>
          <CopyBlock text={fresh} />
        </div>
        <div className="space-y-2">
          <h3 className="text-[13px] font-medium">Land without a checkout</h3>
          <CopyBlock text={land} />
          <p className="text-[12px] text-subtle">
            Agents never need a clone: <span className="font-mono">roll land</span> writes the files in one call, and a conflict exits{" "}
            <span className="font-mono">2</span> with the paths. Over HTTP it&apos;s <span className="font-mono">POST {apiUrl}/land</span>.
          </p>
        </div>
      </div>
    </section>
  );
}
