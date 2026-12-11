import { describe, expect, it } from "vitest";
import { fromForm, fromMarkdown, loadIssueTemplates, loadPullRequestTemplate } from "./repo-templates";
import type { Tree, TreeEntry } from "./code-api";

const BUG_MD = `---
name: Bug report
about: "Something isn't working: tell us"
title: "[Bug]: "
labels: bug, needs-triage
assignees: ''
---

**Describe the bug**
A clear description.
`;

// GitHub's own issue form example, trimmed.
const BUG_FORM = `name: Bug Report
description: File a bug report.  # shown in the chooser
title: "[Bug]: "
labels: ["bug", "triage"]
body:
  - type: markdown
    attributes:
      value: |
        Thanks for taking the time to fill out this bug report!
  - type: textarea
    id: what-happened
    attributes:
      label: What happened?
      description: Also tell us, what did you expect to happen?
      placeholder: Tell us what you see!
      value: "A bug happened!"
    validations:
      required: true
  - type: dropdown
    id: version
    attributes:
      label: Version
      options:
        - 1.0.2 (Default)
        - 1.0.3 (Edge)
  - type: textarea
    attributes:
      label: Steps
      value: |
        1. Go to
        2. Click
  - type: checkboxes
    id: terms
    attributes:
      label: Code of Conduct
      options:
        - label: I agree to follow this project's Code of Conduct
          required: true
`;

describe("issue templates", () => {
  it("reads a Markdown template's front matter and body", () => {
    expect(fromMarkdown(".github/ISSUE_TEMPLATE/bug.md", BUG_MD)).toEqual({
      path: ".github/ISSUE_TEMPLATE/bug.md",
      name: "Bug report",
      about: "Something isn't working: tell us",
      title: "[Bug]: ",
      body: "**Describe the bug**\nA clear description.\n",
      labels: ["bug", "needs-triage"],
    });
    const plain = fromMarkdown("ISSUE_TEMPLATE.md", "## Steps\n");
    expect(plain).toMatchObject({ name: "ISSUE_TEMPLATE", title: "", body: "## Steps\n", labels: [] });
    expect(fromMarkdown("x.md", "---\nlabels:\n  - one\n  - 'two'\n---\nhi").labels).toEqual(["one", "two"]);
  });

  it("turns an issue form into the sections GitHub writes from it", () => {
    expect(fromForm("bug.yml", BUG_FORM)).toEqual({
      path: "bug.yml",
      name: "Bug Report",
      about: "File a bug report.",
      title: "[Bug]: ",
      labels: ["bug", "triage"],
      body:
        "### What happened?\n\nA bug happened!\n\n### Version\n\n### Steps\n\n1. Go to\n2. Click\n\n" +
        "### Code of Conduct\n\n- [ ] I agree to follow this project's Code of Conduct\n",
    });
    expect(fromForm("config.yml", "blank_issues_enabled: false\n")).toBeNull();
    expect(fromForm("bad.yml", "body: [unclosed\n")).toBeNull();
  });

  it("finds a repo's templates where GitHub looks, and none when there are none", async () => {
    const files: Record<string, string> = {
      ".github/ISSUE_TEMPLATE/b_feature.md": "---\nname: Feature\n---\nIdea",
      ".github/ISSUE_TEMPLATE/a_bug.yml": BUG_FORM,
      ".github/ISSUE_TEMPLATE/config.yml": "blank_issues_enabled: true\n",
    };
    const read = fake(files);
    const found = await loadIssueTemplates("o/r", "main", read);
    expect(found.map((t) => t.name)).toEqual(["Bug Report", "Feature"]);

    const single = await loadIssueTemplates("o/r", "main", fake({ "docs/issue_template.md": "Steps:" }));
    expect(single.map((t) => [t.path, t.body])).toEqual([["docs/issue_template.md", "Steps:"]]);

    expect(await loadIssueTemplates("o/r", "main", fake({ "README.md": "hi" }))).toEqual([]);

    expect(await loadPullRequestTemplate("o/r", "main", fake({ ".github/PULL_REQUEST_TEMPLATE.md": "## Summary" }))).toBe("## Summary");
    expect(await loadPullRequestTemplate("o/r", "main", fake({ "pull_request_template.md": "Why:" }))).toBe("Why:");
    expect(await loadPullRequestTemplate("o/r", "main", fake({ "README.md": "hi" }))).toBeNull();
  });
});

/** The repo's files as the tree and blob routes answer them (a missing path is a 404). */
function fake(files: Record<string, string>) {
  const entry = (path: string, kind: TreeEntry["kind"]): TreeEntry => ({
    name: path.split("/").pop()!,
    path,
    kind,
    mode: kind === "dir" ? "040000" : "100644",
    size: kind === "dir" ? null : new TextEncoder().encode(files[path]).length,
    last_change: null,
  });
  return {
    tree: async (_repo: string, rev: string, path = ""): Promise<Tree> => {
      const prefix = path ? `${path}/` : "";
      const names = new Map<string, TreeEntry>();
      for (const f of Object.keys(files)) {
        if (!f.startsWith(prefix)) continue;
        const [first, ...rest] = f.slice(prefix.length).split("/");
        names.set(first, entry(prefix + first, rest.length ? "dir" : "file"));
      }
      if (!names.size) throw Object.assign(new Error("404 Not Found"), { status: 404 });
      return { rev, changeset: "cs", path, entries: [...names.values()] };
    },
    blob: async (_repo: string, _rev: string, path: string) =>
      path in files ? { bytes: new TextEncoder().encode(files[path]), changeset: "cs" } : null,
  };
}
