import { expect, test } from "bun:test";
import { loadFormulaRenderer } from "../web/formula-display.ts";
import { renderAnswer } from "../web/conversation-markdown.ts";

test("formats an assistant answer without turning embedded content into active markup", () => {
  const html = renderAnswer([
    "## Result", "", "- **done**", "", "```html", "<img src=x>", "```", "",
    "<button>Run</button> ![diagram](https://example.com/image.png)",
    "[source](https://example.com/) [local](file:///tmp/log) [action](javascript:alert(1))",
  ].join("\n"));
  expect(html).toContain("<h2>Result</h2>");
  expect(html).toContain("<strong>done</strong>");
  expect(html).toContain("&lt;img src=x&gt;");
  expect(html).toContain("&lt;button&gt;Run&lt;/button&gt; diagram");
  expect(html.match(/href=/g)).toHaveLength(1);
  expect(html).toContain('href="https://example.com/"');
  expect(html).not.toMatch(/<img\b|<button>Run/);
  expect(html).toContain('<figcaption><span>html</span>');
  expect(html).toContain('<span class="code-gutter" aria-hidden="true">1</span><code>&lt;img src=x&gt;\n</code>');
});

test("Mermaid inside a list keeps its original escaped source and a scoped expand control", () => {
  const html = renderAnswer(["- Pipeline", "", "  ```mermaid", "  graph LR", "  A-->B", "  %% <img>", "  ```"].join("\n"));
  expect(html).toContain('data-open-diagram');
  expect(html).toContain('graph LR\nA--&gt;B\n%% &lt;img&gt;\n</code>');
  expect(html).not.toMatch(/<(?:iframe|img|svg)\b/);
});

test("formula preference renders passive MathML and preserves source in raw mode and code", async () => {
  const render = await loadFormulaRenderer();
  const block = "$$\n\\frac{a}{b}\n$$";
  const text = ["Inline $x^2$", "", block, "", "`$literal$`"].join("\n");
  const html = renderAnswer(text, render);
  expect(html).toContain("<msup>");
  expect(html).toContain("<mfrac>");
  expect(html).toContain("<code>$literal$</code>");
  const raw = renderAnswer(text);
  expect(raw).not.toContain("<math");
  expect(raw).toContain("$x^2$");
  expect(raw).toContain(block);
  expect(renderAnswer("$\\href{https://example.com}{link}$", render)).not.toMatch(/<a\b|href=/);
  expect(renderAnswer("Unclosed $x", render)).toContain("Unclosed $x");
});
