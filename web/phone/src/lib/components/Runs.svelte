<script lang="ts">
  import { link } from '$lib/link.svelte';
  import Button from './ui/button.svelte';

  let panel: HTMLDialogElement;
  let selected = $state('');
  const title = $derived(link.runs.find(row => row.id === selected)?.title);
  function show(id = '') {
    selected = id;
    link.readRuns(id || undefined);
    if (!panel.open) panel.showModal();
    panel.scrollTop = 0;
  }
</script>

<Button variant="outline" class="px-2.5" disabled={link.loadingRun} onclick={() => show()}>Flows</Button>
<dialog bind:this={panel} aria-label="Flows" class="m-auto max-h-[85dvh] w-[94vw] max-w-2xl overflow-y-auto rounded-xl border bg-background text-foreground backdrop:bg-black/50">
  <header class="sticky top-0 flex items-center justify-between gap-2 border-b bg-background p-3">
    {#if selected}
      <Button variant="outline" disabled={link.loadingRun} onclick={() => show()}>Back</Button>
    {:else}
      <h2 class="text-sm font-semibold">Recent flows</h2>
    {/if}
    <div class="flex gap-2">
      <Button variant="outline" disabled={link.loadingRun} onclick={() => show(selected)}>Refresh</Button>
      <Button variant="ghost" onclick={() => panel.close()}>Close</Button>
    </div>
  </header>
  <div class="space-y-3 p-3 text-sm">
    {#if link.loadingRun}
      <p role="status">Reading flows…</p>
    {:else if link.runError}
      <p role="alert">Run unavailable. Refresh the list.</p>
    {:else if link.detail}
      <h3 class="font-semibold wrap-anywhere">{title} · {link.detail.status}</h3>
      {#each link.detail.steps as step}
        <div class="flex justify-between gap-2 border-b pb-2">
          <span class="truncate">{step.name}</span>
          <span class:text-destructive={step.status === 'failed'}>{step.status}</span>
        </div>
      {/each}
      {#if link.detail.diff}
        <h3 class="font-semibold">Proposed changes</h3>
        {#if link.detail.cut}<p>Partial diff. Open crc on the Mac for the full review.</p>{/if}
        <pre class="overflow-x-auto rounded-md bg-muted p-2 text-xs leading-5">{link.detail.diff}</pre>
      {/if}
      <p class="text-xs text-muted-foreground">Review and approve on your Mac.</p>
    {:else}
      {#each link.runs as row (row.id)}
        <button class="block w-full rounded-md border p-3 text-left hover:bg-muted" onclick={() => show(row.id)}>
          <span class="block text-xs text-muted-foreground">{row.place} · {row.status}</span>
          <span class="line-clamp-2 wrap-anywhere">{row.title}</span>
        </button>
      {:else}
        <p>No flows yet.</p>
      {/each}
    {/if}
  </div>
</dialog>
