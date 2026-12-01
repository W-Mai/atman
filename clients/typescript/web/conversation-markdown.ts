import { tex } from "@mdit/plugin-tex";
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

// Keep code in one text node so selecting or copying it excludes the gutter.
const codeBlock: NonNullable<typeof markdown.renderer.rules.fence> = (tokens, index) => {
  const { content, info } = tokens[index]!;
  const escape = markdown.utils.escapeHtml;
  const language = info.trim().split(/\s+/, 1)[0] || "code";
  const lines = content.split("\n").length - Number(content.endsWith("\n"));
  const numbers = Array.from({length: lines}, (_, i) => i + 1).join("\n");
  if (language === "mermaid") {
    return `<figure class="answer-code answer-diagram"><figcaption><span>◇　mermaid</span><button type="button" data-open-diagram aria-label="Expand Mermaid diagram" title="Expand diagram">⤢</button></figcaption><div class="diagram-preview"></div><pre><code>${escape(content)}</code></pre></figure>\n`;
  }
  return `<figure class="answer-code"><figcaption><span>${escape(language)}</span><button type="button" data-copy-code aria-label="Copy code">Copy</button></figcaption><pre><span class="code-gutter" aria-hidden="true">${numbers}</span><code>${escape(content)}</code></pre></figure>\n`;
};
markdown.renderer.rules.fence = codeBlock;
markdown.renderer.rules.code_block = codeBlock;

export type FormulaRenderer = typeof import("temml").default.renderToString;
type MathContext = { renderFormula: FormulaRenderer | undefined; source: string; lines?: string[]; count: number };

markdown.use(tex, { render(content, display, context) {
  const env = context as MathContext;
  if (env.renderFormula && content.length <= 2048 && env.count++ < 64) {
    try {
      const math = env.renderFormula(content.trim(), { displayMode:display, trust:false, throwOnError:true, maxExpand:200, maxSize:[16,16] });
      return display ? '<div class="answer-math">' + math + '</div>\n' : math;
    } catch { /* Keep incomplete and unsupported expressions readable. */ }
  }
  return display ? "" : markdown.utils.escapeHtml("$" + content + "$");
} });
const mathBlock = markdown.renderer.rules.math_block!;
markdown.renderer.rules.math_block = (tokens, index, options, context, renderer) => {
  const env = context as MathContext;
  const rendered = mathBlock(tokens, index, options, env, renderer);
  if (rendered) return rendered;
  const block = tokens[index]!;
  env.lines ??= env.source.split("\n");
  const source = block.map && block.level === 0 ? env.lines.slice(...block.map).join("\n") : "$$\n" + block.content.trimEnd() + "\n$$";
  return '<div class="answer-math math-source">' + markdown.utils.escapeHtml(source) + '</div>\n';
};

export function renderAnswer(text: string, renderFormula?: FormulaRenderer): string {
  return markdown.render(text, {renderFormula, source:text, count:0} satisfies MathContext);
}
