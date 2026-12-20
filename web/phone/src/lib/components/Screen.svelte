<script lang="ts">
  import { tick } from 'svelte';
  import { link } from '$lib/link.svelte';

  let box = $state<HTMLPreElement>();
  let following = true;

  function scrolled() {
    if (!box) return;
    following = box.scrollTop + box.clientHeight >= box.scrollHeight - 12;
  }

  $effect(() => {
    void link.beat;
    void link.open?.id;
    if (!following) return;
    void tick().then(() => {
      if (box) box.scrollTop = box.scrollHeight;
    });
  });
</script>

<!-- The terminal as it stands. This is where a question from the agent
     (may it run this?) is asked and answered. -->
<pre
  bind:this={box}
  onscroll={scrolled}
  aria-live="off"
  class="m-0 min-h-0 flex-1 overflow-auto overscroll-contain bg-background px-4 py-3 font-mono text-xs leading-[1.4] whitespace-pre md:text-[13px]">{link.screen}</pre>
