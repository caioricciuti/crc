<script lang="ts">
  import Bot from '@lucide/svelte/icons/bot';
  import PanelLeft from '@lucide/svelte/icons/panel-left';
  import { link } from '$lib/link.svelte';
  import { ui } from '$lib/ui.svelte';
  import { cn } from '$lib/utils';
  import Button from '$lib/components/ui/button.svelte';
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
    {#if link.open && ui.drawer}
      <button type="button" class="fixed inset-0 z-20 bg-black/55 md:hidden" aria-label="Close the sessions" onclick={() => (ui.drawer = false)}></button>
    {/if}
    <aside
      class={cn(
        'h-full shrink-0 overflow-hidden border-r bg-sidebar md:static md:z-auto md:max-w-none md:translate-x-0 md:shadow-none md:transition-[width] md:duration-200',
        ui.pinned ? 'md:w-80' : 'md:w-0 md:border-r-0',
        !link.open && 'w-full',
        link.open && 'fixed inset-y-0 left-0 z-30 w-[86%] max-w-80 shadow-2xl transition-transform duration-200',
        link.open && (ui.drawer ? 'translate-x-0' : '-translate-x-full'),
      )}>
      <div class="h-full w-full md:w-80">
        <Sessions />
      </div>
    </aside>
    <main class={cn('h-full min-w-0 flex-1 md:block', !link.open && 'hidden')}>
      {#if link.open}
        {#key link.open.id}
          <Pane session={link.open} />
        {/key}
      {:else}
        <div class="relative flex h-full flex-col items-center justify-center gap-3 text-center">
          {#if !ui.pinned}
            <Button variant="ghost" size="icon" class="absolute top-2.5 left-2 text-muted-foreground" aria-label="Show the sessions" onclick={() => ui.toggle()}>
              <PanelLeft class="size-[18px]" />
            </Button>
          {/if}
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
