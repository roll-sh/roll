import { describe, expect, it } from "vitest";
import { readmeCode, unescape } from "./readme-code";

describe("a README's code blocks", () => {
  it("are highlighted by their fence's language, copyable, and stay escaped", async () => {
    const html = '<p>x</p>\n<pre><code class="language-ts">const a = &quot;&lt;b&gt;&quot; &amp;&amp; 1;\n</code></pre>\n<pre><code>plain &lt;tag&gt;\n</code></pre>';
    const out = await readmeCode(html);
    expect(out.match(/class="md-copy"/g)).toHaveLength(2);
    expect(out).toContain('<span class="sh-keyword">const</span>');
    expect(out).toContain("&lt;b&gt;");
    expect(out).not.toContain("<b>");
    expect(out).toContain('<div class="md-code"><pre><code>plain &lt;tag&gt;\n</code></pre>');
  });

  it("reads the text an HTML serializer wrote", () => {
    expect(unescape("a &amp;lt; &#60;&#x3e; &nbsp;")).toBe("a &lt; <>  ");
  });
});
