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

<div class="flex h-full items-center justify-center p-5">
  <form onsubmit={pair} class="flex w-full max-w-sm flex-col gap-5 rounded-xl border bg-card p-6 shadow-lg">
    <div class="flex flex-col gap-2">
      <span class="flex size-10 items-center justify-center rounded-lg border border-brand/25 bg-brand/10 text-brand">
        <KeyRound class="size-5" />
      </span>
      <h1 class="m-0 mt-1 text-lg font-semibold tracking-tight">Pair this device</h1>
      <p class="m-0 text-sm text-muted-foreground">
        In crc on the computer choose View, Copy Phone Pairing Link and open it here, or paste the token from the end of that link.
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
      placeholder="Token"
      aria-label="Token"
      class="h-10 w-full rounded-md border border-input bg-transparent px-3 font-mono text-sm outline-none placeholder:font-sans placeholder:text-muted-foreground focus-visible:border-ring focus-visible:ring-[3px] focus-visible:ring-ring/30" />
    <Button type="submit" disabled={!token.trim()}>Pair</Button>
  </form>
</div>
