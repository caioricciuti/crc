<script lang="ts">
  import ArrowUp from '@lucide/svelte/icons/arrow-up';
  import { link } from '$lib/link.svelte';
  import Button from './ui/button.svelte';

  const KEYS: [label: string, bytes: string, name: string][] = [
    ['Enter', '\r', 'Enter'],
    ['Esc', '\u001b', 'Escape'],
    ['1', '1', '1'],
    ['2', '2', '2'],
    ['3', '3', '3'],
    ['↑', '\u001b[A', 'Up'],
    ['↓', '\u001b[B', 'Down'],
    ['Tab', '\t', 'Tab'],
    ['⇧Tab', '\u001b[Z', 'Shift Tab'],
    ['^C', '\u0003', 'Control C'],
  ];

  let { id }: { id: string } = $props();
  const busy = $derived(Boolean(link.pending[id]));
  const disabled = $derived(busy || link.status !== 'connected');
  $effect(() => {
    if (!link.drafts[id]) grow();
  });
  let field = $state<HTMLTextAreaElement>();
  // On a touch keyboard Enter makes a new line and the button sends.
  const touch = matchMedia('(pointer: coarse)').matches;

  function grow() {
    if (!field) return;
    field.style.height = 'auto';
    field.style.height = Math.min(field.scrollHeight, 180) + 'px';
  }

  function send() {
    if (!disabled) link.input(id, link.drafts[id], true);
  }

  function pressed(event: KeyboardEvent) {
    if (event.key !== 'Enter' || event.shiftKey || event.isComposing || touch) return;
    event.preventDefault();
    send();
  }
</script>

<div class="shrink-0 border-t bg-sidebar/90 pb-[env(safe-area-inset-bottom)] backdrop-blur">
  <div class="mx-auto flex w-full max-w-3xl flex-col gap-2 px-3 py-2.5 md:px-6">
    <div class="-mx-1 flex gap-1.5 overflow-x-auto px-1 [scrollbar-width:none]" role="toolbar" aria-label="Keys">
      {#each KEYS as [label, bytes, name] (label)}
        <Button variant="outline" size="key" aria-label={name} {disabled} onclick={() => link.input(id, bytes)}>{label}</Button>
      {/each}
    </div>
    <div role="status" class="text-xs text-muted-foreground empty:hidden">
      {#if link.status !== 'connected'}Reconnecting… Input paused.{:else if busy}Sending…{:else if link.warnings[id]}{link.warnings[id]}{/if}
    </div>
    <form
      class="flex items-end gap-2 rounded-xl border border-input bg-card py-1.5 pr-1.5 pl-3.5 transition-shadow focus-within:border-ring focus-within:ring-[3px] focus-within:ring-ring/30"
      onsubmit={(event) => {
        event.preventDefault();
        send();
      }}>
      <textarea
        bind:this={field}
        bind:value={link.drafts[id]}
        readonly={busy}
        oninput={grow}
        onkeydown={pressed}
        rows="1"
        placeholder="Message"
        autocapitalize="sentences"
        class="max-h-45 min-h-9 min-w-0 flex-1 resize-none bg-transparent py-2 text-base leading-snug outline-none placeholder:text-muted-foreground"></textarea>
      <Button type="submit" size="icon" class="size-9 rounded-xl" disabled={disabled || !link.drafts[id]} aria-label="Send">
        <ArrowUp />
      </Button>
    </form>
  </div>
</div>
