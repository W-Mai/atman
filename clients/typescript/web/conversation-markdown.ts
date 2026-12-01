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

export function renderAnswer(text: string): string {
  return markdown.render(text);
}
