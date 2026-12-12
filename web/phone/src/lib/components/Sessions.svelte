<script lang="ts">
  import Bot from '@lucide/svelte/icons/bot';
  import SquareTerminal from '@lucide/svelte/icons/square-terminal';
  import { link, nameOf, type Session } from '$lib/link.svelte';
  import { cn } from '$lib/utils';
  import Badge from './ui/badge.svelte';

  type Row = { session: Session; label: string; sub: string };
  type Group = { name: string; rows: Row[] };

  // One group per workspace, in the order crc lists them. Agents that
  // have no name for their conversation yet are numbered, so that three
  // in one workspace are three different rows.
  const groups = $derived.by(() => {
    const found = new Map<string, Group>();
    for (const session of link.sessions) {
      const name = nameOf(session);
      let group = found.get(name);
      if (!group) found.set(name, (group = { name, rows: [] }));
      group.rows.push({ session, label: '', sub: '' });
    }
    for (const group of found.values()) {
      let unnamed = 0;
      for (const row of group.rows) {
        const { session } = row;
        if (session.agent) row.label = session.title || `Conversation ${++unnamed}`;
        else row.label = session.title || 'Terminal';
        row.sub = session.folder && session.folder !== group.name ? session.folder : '';
      }
    }
    return [...found.values()];
  });

  const status = $derived(
    link.status === 'connected'
      ? ({ variant: 'ok', text: 'Connected' } as const)
      : link.status === 'connecting'
        ? ({ variant: 'outline', text: 'Connecting' } as const)
        : ({ variant: 'warn', text: 'Reconnecting' } as const),
  );
</script>

<div class="flex h-full min-h-0 flex-col bg-sidebar">
  <header class="flex h-14 shrink-0 items-center justify-between gap-3 border-b px-4 pt-[env(safe-area-inset-top)]">
    <div class="flex items-baseline gap-2">
      <span class="text-[15px] font-semibold tracking-tight">crc</span>
      <span class="text-xs text-muted-foreground">sessions</span>
    </div>
    <Badge variant={status.variant}>
      <span class={cn('size-1.5 rounded-full bg-current', link.status !== 'connected' && 'animate-pulse')}></span>
      {status.text}
    </Badge>
  </header>

  <nav class="min-h-0 flex-1 overflow-y-auto overscroll-contain px-2 py-3" aria-label="Sessions">
    {#if !link.listed}
      <div class="flex flex-col gap-2 px-2" aria-hidden="true">
        {#each [0, 1, 2] as at (at)}
          <div class="h-12 animate-pulse rounded-md bg-muted/60"></div>
        {/each}
      </div>
    {:else}
      {#each groups as group (group.name)}
        <section class="mb-4">
          <h2 class="flex items-center justify-between px-2 pb-1.5 text-[11px] font-medium tracking-wider text-muted-foreground uppercase">
            <span class="truncate">{group.name}</span>
            {#if group.rows.length > 1}<span class="tabular-nums">{group.rows.length}</span>{/if}
          </h2>
          <ul class="m-0 flex list-none flex-col gap-0.5 p-0">
            {#each group.rows as row (row.session.id)}
              {@const on = link.open?.id === row.session.id}
              <li>
                <button
                  type="button"
                  aria-current={on ? 'true' : undefined}
                  onclick={() => link.look(row.session)}
                  class={cn(
                    'flex w-full items-center gap-3 rounded-md px-2.5 py-2.5 text-left transition-colors outline-none focus-visible:ring-[3px] focus-visible:ring-ring/50',
                    on ? 'bg-accent text-accent-foreground' : 'hover:bg-accent/50 active:bg-accent',
                  )}>
                  <span class={cn('flex size-8 shrink-0 items-center justify-center rounded-md border', row.session.agent ? 'border-brand/25 bg-brand/10 text-brand' : 'bg-muted text-muted-foreground')}>
                    {#if row.session.agent}<Bot class="size-4" />{:else}<SquareTerminal class="size-4" />{/if}
                  </span>
                  <span class="flex min-w-0 flex-col">
                    <span class="truncate text-sm font-medium">{row.label}</span>
                    <span class="truncate text-xs text-muted-foreground">
                      {row.session.agent ? 'Claude Code' : 'Shell'}{row.sub ? ` · ${row.sub}` : ''}
                    </span>
                  </span>
                </button>
              </li>
            {/each}
          </ul>
        </section>
      {:else}
        <div class="flex flex-col items-center gap-2 px-4 py-14 text-center">
          <Bot class="size-8 text-muted-foreground opacity-40" />
          <p class="m-0 text-sm font-medium">No sessions are running</p>
          <p class="m-0 text-xs text-muted-foreground">Start an agent in crc on the computer and it shows up here. Plain shells are listed only when the phone_shells setting is on.</p>
        </div>
      {/each}
    {/if}
  </nav>
</div>
