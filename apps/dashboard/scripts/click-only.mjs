#!/usr/bin/env node
// Every non-interactive JSX element with an onClick and no role, tabIndex or key handler: what a
// keyboard can't reach. Rows that open or select spread `pressable` (components/ui.tsx) instead.
//   node apps/dashboard/scripts/click-only.mjs apps/dashboard
import { createRequire } from "node:module";
import { readFileSync } from "node:fs";
import { execSync } from "node:child_process";
const root = process.argv[2];
const require = createRequire(root + "/package.json");
const ts = require("typescript");
const files = execSync(`git -C ${root} ls-files 'src/**/*.tsx'`).toString().trim().split("\n").filter((f) => !f.endsWith(".test.tsx"));
const tags = new Set(["li", "tr", "td", "div", "span", "p", "section", "article", "img", "svg", "g", "rect", "circle", "path", "header", "footer", "label", "h3", "h2"]);
for (const f of files) {
  const src = ts.createSourceFile(f, readFileSync(`${root}/${f}`, "utf8"), ts.ScriptTarget.Latest, true, ts.ScriptKind.TSX);
  const visit = (n) => {
    if (ts.isJsxOpeningElement(n) || ts.isJsxSelfClosingElement(n)) {
      const tag = n.tagName.getText();
      if (tags.has(tag)) {
        const names = n.attributes.properties.filter(ts.isJsxAttribute).map((a) => a.name.getText());
        if (names.includes("onClick") && !names.some((x) => ["role", "tabIndex", "onKeyDown", "onKeyUp", "aria-hidden"].includes(x))) {
          const { line } = src.getLineAndCharacterOfPosition(n.getStart());
          console.log(`${f}:${line + 1} <${tag}>`);
        }
      }
    }
    ts.forEachChild(n, visit);
  };
  visit(src);
}
