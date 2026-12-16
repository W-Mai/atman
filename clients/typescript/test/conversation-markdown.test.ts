import { expect, test } from "bun:test";
import { loadFormulaRenderer } from "../web/formula-display.ts";
import { hasMathSyntax, hasTrailingOpenMermaidFence, renderAnswer } from "../web/conversation-markdown.ts";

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

test("Mermaid inside a list keeps its original escaped source and interactive toolbar controls", () => {
  const html = renderAnswer(["- Pipeline", "", "  ```mermaid", "  graph LR", "  A-->B", "  %% <img>", "  ```"].join("\n"));
  expect(html).toContain('data-open-diagram');
  expect(html).toContain('data-diagram-zoom="in"');
  expect(html).toContain('data-diagram-svg');
  expect(html).toContain('data-diagram-toggle-source');
  expect(html).toContain('graph LR\nA--&gt;B\n%% &lt;img&gt;\n</code>');
  expect(html).not.toMatch(/<(?:iframe|img|svg)\b/);

  expect(hasTrailingOpenMermaidFence("```mermaid\ngraph TD\nA-->B")).toBe(true);
  expect(hasTrailingOpenMermaidFence("```mermaid\ngraph TD\nA-->B\n```")).toBe(false);
  expect(hasTrailingOpenMermaidFence("```ts\nconst x = 1;")).toBe(false);
});

test("formula preference renders KaTeX across dollar, bracket, and fenced math syntaxes while preserving raw mode and security", async () => {
  const render = await loadFormulaRenderer();
  expect(render).toBeDefined();
  const block = "$$\n\\frac{a}{b}\n$$";
  const bracketInline = "Bracket \\(\\alpha + \\beta\\)";
  const bracketBlock = "\\[\n\\int_0^\\infty e^{-x^2}\\,dx = \\frac{\\sqrt{\\pi}}{2}\n\\]";
  const fenced = "```math\n\\sum_{n=1}^{\\infty} \\frac{1}{n^2} = \\frac{\\pi^2}{6}\n```";
  const latexFence = "```latex\n\\det(A - \\lambda I) = 0\n```";
  const text = ["Inline $x^2$", "", block, "", bracketInline, "", bracketBlock, "", fenced, "", latexFence, "", "`$literal$`"].join("\n");

  expect(hasMathSyntax("plain text")).toBe(false);
  expect(hasMathSyntax("Inline $x$")).toBe(true);
  expect(hasMathSyntax("Bracket \\(x\\)")).toBe(true);
  expect(hasMathSyntax("Display \\[x\\]")).toBe(true);
  expect(hasMathSyntax("```latex\nx\n```")).toBe(true);

  const html = renderAnswer(text, render);
  expect(html).toContain("katex-html");
  expect(html).toContain("<msup>");
  expect(html).toContain("<mfrac>");
  expect(html).toContain('data-tex="x^2"');
  expect(html).toContain('data-tex="\\alpha + \\beta"');
  expect(html).toContain("data-copy-tex");
  expect(html).toContain("<code>$literal$</code>");

  const raw = renderAnswer(text);
  expect(raw).not.toContain("<math");
  expect(raw).toContain("$x^2$");
  expect(raw).toContain(block);
  expect(raw).toContain("\\(\\alpha + \\beta\\)");
  expect(raw).toContain(bracketBlock);
  expect(raw).toContain("<span>math</span>");

  expect(renderAnswer("$\\href{https://example.com}{link}$", render)).not.toMatch(/<a\b|href=/);
  expect(renderAnswer("Unclosed $x", render)).toContain("Unclosed $x");
  expect(renderAnswer("Broken $\\unknowncommand{1}$ stays readable", render)).toContain("$\\unknowncommand{1}$");
});
