<script lang="ts">
  import KeyRound from '@lucide/svelte/icons/key-round';
  import { link } from '$lib/link.svelte';
  import Button from './ui/button.svelte';

  let token = $state('');

  function pair(event: SubmitEvent) {
    event.preventDefault();
    link.pair(token);
    token = '';
  }
</script>

<div class="flex min-h-full items-center justify-center bg-sidebar p-5">
  <form onsubmit={pair} class="pairing flex w-full max-w-sm flex-col gap-5 rounded-2xl border bg-card p-6 shadow-lg shadow-black/5">
    <div class="flex flex-col gap-2">
      <span class="flex size-10 items-center justify-center rounded-lg border border-brand/25 bg-brand/10 text-brand">
        <KeyRound class="size-5" />
      </span>
      <h1 class="m-0 mt-1 text-lg font-semibold tracking-tight">Pair with crc</h1>
      <p class="m-0 text-sm text-muted-foreground">
        On your Mac, choose <strong>View → Copy Phone Pairing Link</strong> in crc. Open the link here or paste its token below.
      </p>
    </div>
    {#if link.status === 'refused'}
      <p class="m-0 rounded-md border border-destructive/30 bg-destructive/10 px-3 py-2 text-sm text-destructive" role="alert">
        That token was refused. Copy a fresh link from crc.
      </p>
    {/if}
    <input
      bind:value={token}
      type="password"
      autocomplete="off"
      autocapitalize="off"
      spellcheck="false"
      placeholder="Pairing token"
      aria-label="Token"
      class="h-11 w-full rounded-lg border border-input bg-background px-3 font-mono text-base outline-none placeholder:font-sans placeholder:text-muted-foreground focus-visible:border-ring focus-visible:ring-[3px] focus-visible:ring-ring/30" />
    <Button class="h-11" type="submit" disabled={!token.trim()}>Pair</Button>
  </form>
</div>
