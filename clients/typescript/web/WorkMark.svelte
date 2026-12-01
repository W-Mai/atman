<script lang="ts">
  let { running = false }: { running?: boolean } = $props();
</script>

<span aria-hidden="true" class="braille" class:spinning={running}>⣿</span>

<style>
  .braille { color: inherit; }
  .spinning { display: inline-grid; color: transparent !important; position: relative; }
  .spinning::after {
    position: absolute; inset: 0; color: var(--work-dot, var(--accent)); content: "⠋";
    animation: work-dots 1s steps(1, end) infinite;
  }
  @keyframes work-dots {
    0% { content: "⠋"; } 10% { content: "⠙"; } 20% { content: "⠹"; } 30% { content: "⠸"; }
    40% { content: "⠼"; } 50% { content: "⠴"; } 60% { content: "⠦"; } 70% { content: "⠧"; }
    80% { content: "⠇"; } 90% { content: "⠏"; }
  }
  @media (prefers-reduced-motion: reduce) { .spinning::after { animation: none; } }
</style>
