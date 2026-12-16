import { tex } from "@mdit/plugin-tex";
import type { KatexOptions } from "katex";
import MarkdownIt from "markdown-it";

// Conversation images have their own authorized loader. Markdown stays passive.
const markdown = new MarkdownIt({ html: false, linkify: false });
markdown.validateLink = (href) => /^https?:\/\//i.test(href);
markdown.renderer.rules.image = (tokens, index, options, env, renderer) =>
  markdown.utils.escapeHtml(renderer.renderInlineAsText(tokens[index]!.children ?? [], options, env));
markdown.renderer.rules.link_open = (tokens, index, options, _env, renderer) => {
  tokens[index]!.attrSet("target", "_blank");
  tokens[index]!.attrSet("rel", "noopener noreferrer");
  return renderer.renderToken(tokens, index, options);
};

export type FormulaRenderer = (tex: string, options?: KatexOptions) => string;
type MathContext = { renderFormula: FormulaRenderer | undefined; source: string; lines?: string[]; count: number };

const MAX_FORMULA_CHARS = 8192;
const MAX_FORMULAS_PER_MESSAGE = 256;
const MATH_FENCE_LANGUAGES = new Set(["math", "latex", "tex"]);

/** Fast pre-check so KaTeX is lazy-loaded only when a message contains math delimiters or fences. */
export function hasMathSyntax(text: string): boolean {
  return text.includes("$")
    || text.includes("\\(")
    || text.includes("\\[")
    || /```[ \t]*(?:math|latex|tex)(?:\s|$)/i.test(text);
}

/** True when a streaming message ends inside an unclosed ```mermaid fence. */
export function hasTrailingOpenMermaidFence(text: string): boolean {
  const lines = text.split("\n");
  let openLang: string | null = null;
  for (const line of lines) {
    const match = /^\s*(`{3,})([^\n]*)$/.exec(line);
    if (!match) continue;
    const info = match[2]!.trim().split(/\s+/, 1)[0]?.toLowerCase() ?? "";
    if (openLang === null) {
      openLang = info;
    } else if (!info) {
      openLang = null;
    }
  }
  return openLang === "mermaid";
}

function renderFormulaHtml(content: string, display: boolean, env: MathContext): string | undefined {
  const trimmed = content.trim();
  if (!trimmed || !env.renderFormula || trimmed.length > MAX_FORMULA_CHARS || env.count >= MAX_FORMULAS_PER_MESSAGE) {
    return undefined;
  }
  env.count += 1;
  try {
    const math = env.renderFormula(trimmed, {
      displayMode: display,
      trust: false,
      strict: false,
      throwOnError: true,
      output: "htmlAndMathml",
      maxExpand: 500,
      maxSize: 16,
    });
    const escapedTex = markdown.utils.escapeHtml(trimmed);
    if (display) {
      return `<div class="answer-math" data-tex="${escapedTex}">${math}<button type="button" class="math-copy" data-copy-tex aria-label="Copy LaTeX" title="Copy LaTeX">LaTeX</button></div>\n`;
    }
    return `<span class="answer-math-inline" data-tex="${escapedTex}" title="Click to copy LaTeX">${math}</span>`;
  } catch {
    /* Keep incomplete and unsupported expressions readable. */
    return undefined;
  }
}

// Keep code in one text node so selecting or copying it excludes the gutter.
const codeBlock: NonNullable<typeof markdown.renderer.rules.fence> = (tokens, index, _options, context) => {
  const { content, info } = tokens[index]!;
  const escape = markdown.utils.escapeHtml;
  const language = info.trim().split(/\s+/, 1)[0] || "code";
  if (MATH_FENCE_LANGUAGES.has(language.toLowerCase())) {
    const rendered = renderFormulaHtml(content, true, context as MathContext);
    if (rendered) return rendered;
  }
  const lines = content.split("\n").length - Number(content.endsWith("\n"));
  const numbers = Array.from({ length: lines }, (_, i) => i + 1).join("\n");
  if (language === "mermaid") {
    return `<figure class="answer-code answer-diagram"><figcaption><span>◇　mermaid</span><span class="diagram-actions"><button type="button" data-diagram-zoom="out" aria-label="Zoom out" title="Zoom out">−</button><span class="diagram-scale" data-diagram-scale>100%</span><button type="button" data-diagram-zoom="in" aria-label="Zoom in" title="Zoom in">+</button><button type="button" data-diagram-zoom="fit" aria-label="Fit diagram" title="Fit">Fit</button><button type="button" data-diagram-toggle-source aria-label="Toggle diagram source" title="Toggle source">Source</button><button type="button" data-copy-code aria-label="Copy code" title="Copy source">Copy</button><button type="button" data-diagram-svg aria-label="Download SVG" title="Download SVG">SVG</button><button type="button" data-open-diagram aria-label="Expand Mermaid diagram" title="Expand diagram">⤢</button></span></figcaption><div class="diagram-preview"></div><div class="diagram-error" role="status" hidden></div><pre><code>${escape(content)}</code></pre></figure>\n`;
  }
  return `<figure class="answer-code"><figcaption><span>${escape(language)}</span><button type="button" data-copy-code aria-label="Copy code">Copy</button></figcaption><pre><span class="code-gutter" aria-hidden="true">${numbers}</span><code>${escape(content)}</code></pre></figure>\n`;
};
markdown.renderer.rules.fence = codeBlock;
markdown.renderer.rules.code_block = codeBlock;

markdown.use(tex, {
  delimiters: "all",
  render(content, display, context) {
    return renderFormulaHtml(content, display, context as MathContext) ?? "";
  },
});

const mathInline = markdown.renderer.rules.math_inline!;
markdown.renderer.rules.math_inline = (tokens, index, options, context, renderer) => {
  const rendered = mathInline(tokens, index, options, context, renderer);
  if (rendered) return rendered;
  const token = tokens[index]!;
  const raw = token.markup === "\\(" ? `\\(${token.content}\\)` : `$${token.content}$`;
  return markdown.utils.escapeHtml(raw);
};

const mathBlock = markdown.renderer.rules.math_block!;
markdown.renderer.rules.math_block = (tokens, index, options, context, renderer) => {
  const env = context as MathContext;
  const rendered = mathBlock(tokens, index, options, env, renderer);
  if (rendered) return rendered;
  const block = tokens[index]!;
  env.lines ??= env.source.split("\n");
  const fallback = block.markup === "\\["
    ? `\\[\n${block.content.trimEnd()}\n\\]`
    : `$$\n${block.content.trimEnd()}\n$$`;
  const source = block.map && block.level === 0 ? env.lines.slice(...block.map).join("\n") : fallback;
  return '<div class="answer-math math-source">' + markdown.utils.escapeHtml(source) + '</div>\n';
};

export function renderAnswer(text: string, renderFormula?: FormulaRenderer): string {
  return markdown.render(text, { renderFormula, source: text, count: 0 } satisfies MathContext);
}
