import { expect, it } from "vitest";
import { diffTree, filterTree, type DiffTreeNode } from "./diff-tree";

const show = (ns: DiffTreeNode[]): unknown => ns.map((n) => (n.kind === "dir" ? { [n.name]: show(n.children) } : n.name));

it("lays a diff's files out as a tree, folders first, a run of lone folders as one", () => {
  const tree = diffTree(["src/components/code/diff.tsx", "src/components/code/tree.tsx", "README.md", "src/lib/a.ts", "docs/x.md"]);
  expect(show(tree)).toEqual([{ docs: ["x.md"] }, { src: [{ "components/code": ["diff.tsx", "tree.tsx"] }, { lib: ["a.ts"] }] }, "README.md"]);
  expect(tree[1].kind === "dir" && tree[1].children[0].path).toBe("src/components/code");
});

it("narrows to the files whose path holds the filter, in any case", () => {
  const tree = diffTree(["src/a.ts", "src/B.ts", "docs/b.md"]);
  expect(show(filterTree(tree, "b."))).toEqual([{ docs: ["b.md"] }, { src: ["B.ts"] }]);
  expect(filterTree(tree, "  ")).toBe(tree);
});
