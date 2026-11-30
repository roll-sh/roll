#!/usr/bin/env node
// Lists text inputs where Enter does nothing (no form or key-handling container around them in their
// file, no key handler of their own), search and filter boxes left out:
//   node apps/dashboard/scripts/enter-does-nothing.mjs apps/dashboard [list]
import { createRequire } from "node:module";
import { readFileSync } from "node:fs";
import { execSync } from "node:child_process";
const root = process.argv[2];
const ts = createRequire(root + "/package.json")("typescript");
const files = execSync(`git -C ${root} ls-files 'src/components/**/*.tsx'`).toString().trim().split("\n").filter((f) => !f.endsWith(".test.tsx") && !f.includes("/agents/") && !f.includes("/marketing/"));
const per = {}; let n = 0;
for (const f of files) {
  const src = ts.createSourceFile(f, readFileSync(`${root}/${f}`, "utf8"), ts.ScriptTarget.Latest, true, ts.ScriptKind.TSX);
  const visit = (node, inForm) => {
    if ((ts.isJsxElement(node) && node.openingElement.tagName.getText() === "form") || (ts.isJsxSelfClosingElement(node) && node.tagName.getText() === "form")) inForm = true;
    // A container with its own key handler (`enterSubmits`) takes Enter for the fields inside it.
    if (ts.isJsxElement(node) && node.openingElement.attributes.properties.some((a) => ts.isJsxAttribute(a) && a.name.getText() === "onKeyDown")) inForm = true;
    if (ts.isJsxSelfClosingElement(node) && node.tagName.getText() === "input" && !inForm) {
      const attrs = Object.fromEntries(node.attributes.properties.filter(ts.isJsxAttribute).map((a) => [a.name.getText(), a.initializer?.getText() ?? "true"]));
      const type = (attrs.type ?? '"text"').replace(/"/g, "");
      const ph = attrs.placeholder ?? attrs["aria-label"] ?? "";
      if (["text", "email", "password", "url", "number"].includes(type) && !attrs.onKeyDown && !/filter|search|find|query|prefix|go to/i.test(ph) && !attrs.readOnly && !attrs.disabled) {
        n++; per[f] = (per[f] ?? 0) + 1;
        if (process.argv[3]) console.log(`${f}:${src.getLineAndCharacterOfPosition(node.getStart()).line + 1} ph=${ph.slice(0, 40)}`);
      }
    }
    ts.forEachChild(node, (c) => visit(c, inForm));
  };
  visit(src, false);
}
console.log(Object.entries(per).sort((a, b) => b[1] - a[1]).slice(0, 30).map(([f, c]) => `${c} ${f}`).join("\n"));
console.log("total", n, "in", Object.keys(per).length, "files");
