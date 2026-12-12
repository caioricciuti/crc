<script lang="ts">
  import { blocks, type Span } from '$lib/markdown';

  let { text }: { text: string } = $props();
  const parsed = $derived(blocks(text));
</script>

{#snippet spans(list: Span[])}
  {#each list as span, at (at)}
    {#if span.kind === 'code'}
      <code class="rounded-sm border bg-muted px-1 py-px font-mono text-[0.86em]">{span.text}</code>
    {:else if span.kind === 'bold'}
      <strong class="font-semibold">{span.text}</strong>
    {:else if span.kind === 'link'}
      <a class="text-brand underline-offset-4 hover:underline" href={span.href} target="_blank" rel="noopener noreferrer">{span.text}</a>
    {:else}{span.text}{/if}
  {/each}
{/snippet}

<div class="flex min-w-0 flex-col gap-2.5 text-[15px] leading-relaxed">
  {#each parsed as block, at (at)}
    {#if block.kind === 'pre'}
      <pre class="overflow-x-auto rounded-lg border bg-card px-3.5 py-3 font-mono text-xs leading-relaxed">{block.text}</pre>
    {:else if block.kind === 'head'}
      <div class="mt-1.5 font-semibold tracking-tight">{@render spans(block.spans)}</div>
    {:else if block.kind === 'item'}
      <div class="flex gap-2.5 whitespace-pre-wrap" style:margin-left="{block.indent * 6}px">
        <span class="min-w-4 shrink-0 text-right text-muted-foreground tabular-nums">{block.mark}</span>
        <span class="min-w-0 wrap-anywhere">{@render spans(block.spans)}</span>
      </div>
    {:else}
      <p class="m-0 wrap-anywhere whitespace-pre-wrap">{@render spans(block.spans)}</p>
    {/if}
  {/each}
</div>
