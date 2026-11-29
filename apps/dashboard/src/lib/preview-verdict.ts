import type { PreviewRead } from "./code-api";
import { checkSummary, endpointSlower, type Preview } from "./previews-api";

/** A section of the preview's sheet a verdict item jumps to. */
export type VerdictTarget = "secrets" | "services" | "browser" | "visual" | "api" | "schema" | "checks" | "endpoints" | "routes" | "errors";

export interface VerdictItem {
  target: VerdictTarget;
  text: string;
  /** `danger`: breaks something; `attention`: waits on someone; `note`: worth a look. */
  tone: "danger" | "attention" | "note";
}

const plural = (n: number, one: string, many = `${one}s`) => `${n} ${n === 1 ? one : many}`;

/** What a preview's sheet leads with (Vercel's deployment summary, Chromatic's build status):
 * what changed against main and what waits on someone, most serious first, each pointing at its
 * section. Empty when nothing is new. Built from the preview's record, led by roll's reviewer's
 * read of its changed pages (`read`, the change's latest roll review's) when it's about this head:
 * advice, so it never says a page is accepted.
 *
 * The pull request comment leads with the same items in one line
 * (`crates/code-control/src/github/verdict.rs`, all but the reviewer's read): change both together.
 * Both tests read `crates/code-control/tests/fixtures/preview-verdict.json`, so a rule moved,
 * reworded or added on one side only fails the other's. */
export function verdict(p: Preview, read?: PreviewRead | null): VerdictItem[] {
  const out: VerdictItem[] = [];
  if (read && read.head === p.head && p.visual_review?.state === "changed") {
    const total = read.explained.length + read.unexplained.length + read.unjudged.length;
    const missing = read.unexplained.length;
    out.push({
      target: "visual",
      text: `roll's reviewer: the diff explains ${read.explained.length} of ${plural(total, "changed page")}${missing ? `; ${missing} it doesn't` : ""}`,
      tone: missing ? "attention" : "note",
    });
  }
  const served = p.served_secrets?.length ?? 0;
  if (served) out.push({ target: "secrets", text: `${plural(served, "secret value")} in what it serves`, tone: "danger" });
  const failed = p.services.filter((s) => s.state === "failed").length;
  if (failed) out.push({ target: "services", text: `${plural(failed, "service")} failed`, tone: "danger" });
  const checks = p.browser_checks?.filter((c) => c.state === "failed").length ?? 0;
  if (checks) out.push({ target: "browser", text: `${plural(checks, "browser check")} failed`, tone: "danger" });
  // What breaks inside the operations it keeps, and the operations it removes.
  const breaking = (p.base_change?.api_breaking?.length ?? 0) + (p.base_change?.api?.removed_n ?? 0);
  if (breaking) out.push({ target: "api", text: `${plural(breaking, "breaking API change")}`, tone: "danger" });
  const reshaped = p.base_change?.endpoints?.filter((e) => e.shape_changes?.length).length ?? 0;
  if (reshaped) out.push({ target: "endpoints", text: reshaped === 1 ? "1 endpoint's answer changed shape" : `${reshaped} endpoints' answers changed shape`, tone: "danger" });
  const risks = p.schema_risks?.length ?? 0;
  if (risks) out.push({ target: "schema", text: `${plural(risks, "migration risk")}`, tone: "danger" });
  const added = checkSummary(p).added ?? 0;
  if (added > 0) out.push({ target: "checks", text: `${plural(added, "new problem")} against ${p.base_change?.branch ?? "main"}`, tone: "danger" });
  const newErrors = p.new_errors?.total ?? 0;
  if (newErrors) out.push({ target: "errors", text: `${plural(newErrors, "new error")} against ${p.new_errors?.branch}`, tone: "danger" });
  const v = p.visual_review;
  if (v?.state === "refused") out.push({ target: "visual", text: "the visual review was refused", tone: "danger" });
  if (v?.state === "changed") {
    // The pages nobody accepted yet (all of them when none says).
    const n = v.pages.filter((x) => !x.by).length || v.pages.length || 1;
    out.push({ target: "visual", text: `${plural(n, "page")} ${n === 1 ? "differs" : "differ"} from ${v.branch}${v.required ? ": review before it lands" : ""}`, tone: "attention" });
  }
  const slower = p.base_change?.endpoints?.filter(endpointSlower).length ?? 0;
  if (slower) out.push({ target: "endpoints", text: `${plural(slower, "endpoint")} slower than ${p.base_change?.branch ?? "main"}`, tone: "note" });
  const routes = p.slower_routes?.routes.length ?? 0;
  const budgeted = p.slower_routes?.routes.some((r) => r.budget_ms != null) ?? false;
  if (routes) out.push({ target: "routes", text: `${plural(routes, "route")} slower than ${p.slower_routes?.branch}${budgeted ? " or over budget" : ""}`, tone: budgeted ? "danger" : "note" });
  const moving = v?.pages.filter((x) => x.unstable).length ?? 0;
  if (moving) out.push({ target: "visual", text: `${plural(moving, "page")} ${moving === 1 ? "moves" : "move"} by itself`, tone: "note" });
  return out;
}
