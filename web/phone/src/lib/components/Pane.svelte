<script lang="ts">
  import { Tabs } from 'bits-ui';
  import PanelLeft from '@lucide/svelte/icons/panel-left';
  import MessageSquare from '@lucide/svelte/icons/message-square';
  import Monitor from '@lucide/svelte/icons/monitor';
  import { aboutOf, nameOf, type Session } from '$lib/link.svelte';
  import { ui } from '$lib/ui.svelte';
  import Button from './ui/button.svelte';
  import Chat from './Chat.svelte';
  import Composer from './Composer.svelte';
  import Screen from './Screen.svelte';

  let { session }: { session: Session } = $props();

  let view = $state('chat');
  // A shell has no conversation: it opens on its screen, and moves to the
  // chat when an agent starts in it. Only that change moves the view, so a
  // refreshed list leaves the person's own choice alone.
  const agent = $derived(session.agent);
  $effect(() => {
    view = agent ? 'chat' : 'screen';
  });

  const trigger =
    'inline-flex h-8 items-center gap-1.5 rounded-md px-2.5 text-xs font-medium text-muted-foreground transition-colors outline-none focus-visible:ring-[3px] focus-visible:ring-ring/50 data-[state=active]:bg-card data-[state=active]:text-brand data-[state=active]:ring-1 data-[state=active]:ring-brand/20 data-[state=active]:shadow-sm [&_svg]:size-3.5';
</script>

<div class="flex h-full min-h-0 min-w-0 flex-col">
  <header class="flex h-[calc(3.75rem+env(safe-area-inset-top))] shrink-0 bg-sidebar items-center gap-2 border-b px-2 pt-[env(safe-area-inset-top)] md:px-3">
    <Button variant="ghost" size="icon" class="text-muted-foreground" aria-label="Show or hide the sessions" onclick={() => ui.toggle()}>
      <PanelLeft class="size-[18px]" />
    </Button>
    <div class="flex min-w-0 flex-1 flex-col">
      <span class="truncate text-sm leading-tight font-semibold">{nameOf(session)}</span>
      <span class="truncate text-xs text-muted-foreground">{aboutOf(session) || (session.agent ? 'Claude Code' : 'Shell')}</span>
    </div>
    <Tabs.Root bind:value={view}>
      <Tabs.List class="inline-flex h-10 items-center gap-0.5 rounded-xl border bg-muted p-1" aria-label="View">
        <Tabs.Trigger value="chat" class={trigger}><MessageSquare />Chat</Tabs.Trigger>
        <Tabs.Trigger value="screen" class={trigger}><Monitor />Screen</Tabs.Trigger>
      </Tabs.List>
    </Tabs.Root>
  </header>

  {#if view === 'chat'}<Chat />{:else}<Screen />{/if}
  {#if session.permission}<div class="border-t border-warn/20 bg-warn/10 px-4 py-2 text-sm font-medium text-warn">Needs permission · Check Screen</div>{/if}
  <Composer id={session.id} />
</div>
