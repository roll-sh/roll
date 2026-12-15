import { expect, it } from "vitest";
import { parseNotebook } from "./notebook";

it("reads a notebook's cells and what they printed, keeping nothing that could run", () => {
  const nb = parseNotebook(
    JSON.stringify({
      nbformat: 4,
      metadata: { kernelspec: { language: "python" }, language_info: { name: "python" } },
      cells: [
        { cell_type: "markdown", source: ["# Title\n", "Some *text*"] },
        {
          cell_type: "code",
          execution_count: 3,
          source: "print(1)\n",
          outputs: [
            // Printed as a terminal shows it: colours out, a progress line as it was left.
            { output_type: "stream", name: "stdout", text: ["\u001b[32m1\u001b[0m\n", "10%\r50%\r100%\n"] },
            // HTML is left out for its plain text; a picture only as checked base64.
            { output_type: "display_data", data: { "text/html": "<script>alert(1)</script>", "text/plain": "<DataFrame>" } },
            { output_type: "display_data", data: { "image/png": "iVBORw0K\nGgo=", "text/plain": "<Figure>" } },
            { output_type: "display_data", data: { "image/png": "javascript:alert(1)", "text/plain": "<bad>" } },
            { output_type: "display_data", data: { "text/html": "<b>only html</b>" } },
            { output_type: "error", ename: "ValueError", evalue: "no", traceback: ["\u001b[0;31mValueError\u001b[0m: no"] },
          ],
        },
        { cell_type: "raw", source: "raw text" },
      ],
    }),
  );
  expect([nb?.lang, nb?.truncated]).toEqual(["python", false]);
  expect(nb?.cells).toEqual([
    { kind: "markdown", source: "# Title\nSome *text*" },
    {
      kind: "code",
      source: "print(1)",
      count: 3,
      outputs: [
        { kind: "text", text: "1\n100%\n", error: false },
        { kind: "text", text: "<DataFrame>" },
        { kind: "image", src: "data:image/png;base64,iVBORw0KGgo=" },
        { kind: "text", text: "<bad>" },
        { kind: "text", text: "ValueError: no\n", error: true },
      ],
    },
    { kind: "raw", source: "raw text" },
  ]);
  // Not a notebook: the page shows the file's source.
  expect(parseNotebook("{\"a\": 1}")).toBeNull();
  expect(parseNotebook("not json")).toBeNull();
});
