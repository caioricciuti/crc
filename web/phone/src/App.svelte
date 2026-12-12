<script lang="ts">
  import Bot from '@lucide/svelte/icons/bot';
  import { link } from '$lib/link.svelte';
  import { cn } from '$lib/utils';
  import Pairing from '$lib/components/Pairing.svelte';
  import Pane from '$lib/components/Pane.svelte';
  import Sessions from '$lib/components/Sessions.svelte';

  const unpaired = $derived(link.status === 'unpaired' || link.status === 'refused');
</script>

{#if unpaired}
  <Pairing />
{:else}
  <!-- Wide: the sessions beside the one that is open. Narrow: one or the
       other, as on a phone. -->
  <div class="flex h-full min-h-0">
    <aside class={cn('h-full w-full shrink-0 border-r md:block md:w-80', link.open && 'hidden')}>
      <Sessions />
    </aside>
    <main class={cn('h-full min-w-0 flex-1 md:block', !link.open && 'hidden')}>
      {#if link.open}
        {#key link.open.id}
          <Pane session={link.open} />
        {/key}
      {:else}
        <div class="flex h-full flex-col items-center justify-center gap-3 text-center">
          <span class="flex size-12 items-center justify-center rounded-xl border bg-card text-muted-foreground">
            <Bot class="size-6" />
          </span>
          <p class="m-0 text-sm font-medium">Pick a session</p>
          <p class="m-0 max-w-xs text-sm text-muted-foreground">The conversation and the live terminal of each agent running in crc.</p>
        </div>
      {/if}
    </main>
  </div>
{/if}
