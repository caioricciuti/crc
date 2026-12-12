<script lang="ts">
  import { tick } from 'svelte';
  import Info from '@lucide/svelte/icons/info';
  import MessageSquare from '@lucide/svelte/icons/message-square';
  import Wrench from '@lucide/svelte/icons/wrench';
  import { link } from '$lib/link.svelte';
  import Prose from './Prose.svelte';

  let box = $state<HTMLDivElement>();
  // Whether the reader is at the end, and so follows what is said next.
  let following = true;

  function scrolled() {
    if (!box) return;
    following = box.scrollTop + box.clientHeight >= box.scrollHeight - 60;
  }

  $effect(() => {
    void link.beat;
    void link.open?.id;
    if (!following) return;
    void tick().then(() => {
      if (box) box.scrollTop = box.scrollHeight;
    });
  });

  $effect(() => {
    void link.open?.id;
    following = true;
  });
</script>

<div bind:this={box} onscroll={scrolled} class="min-h-0 flex-1 overflow-y-auto overscroll-contain">
  <div class="mx-auto flex w-full max-w-3xl flex-col gap-4 px-4 py-5 md:px-6">
    {#if !link.sure}
      <div class="flex gap-2.5 rounded-lg border border-dashed px-3 py-2.5 text-[13px] text-muted-foreground">
        <Info class="mt-0.5 size-4 shrink-0" />
        <span>Matched by folder: with two agents in one folder this may be the other's conversation. The screen is always this terminal's.</span>
      </div>
    {/if}
    {#each link.items as item, at (at)}
      {#if 'tool' in item}
        <div class="flex items-center gap-2 font-mono text-xs text-muted-foreground">
          <Wrench class="size-3.5 shrink-0 opacity-70" />
          <span class="shrink-0 font-semibold text-foreground/80">{item.tool}</span>
          <span class="truncate">{item.what}</span>
        </div>
      {:else if item.by === 'person'}
        <div class="max-w-[85%] self-end rounded-2xl rounded-br-md bg-secondary px-3.5 py-2 text-[15px] leading-relaxed wrap-anywhere whitespace-pre-wrap">
          {item.text}
        </div>
      {:else}
        <Prose text={item.text} />
      {/if}
    {:else}
      <div class="flex flex-col items-center gap-3 py-16 text-center text-sm text-muted-foreground">
        <MessageSquare class="size-8 opacity-40" />
        {#if link.open?.agent}
          <span>Nothing said yet.</span>
        {:else}
          <span>No agent runs here. The screen shows the terminal.</span>
        {/if}
      </div>
    {/each}
  </div>
</div>
