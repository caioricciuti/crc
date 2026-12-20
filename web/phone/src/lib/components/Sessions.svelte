<script lang="ts">
  import Bot from '@lucide/svelte/icons/bot';
  import LoaderCircle from '@lucide/svelte/icons/loader-circle';
  import PanelLeftClose from '@lucide/svelte/icons/panel-left-close';
  import Plus from '@lucide/svelte/icons/plus';
  import X from '@lucide/svelte/icons/x';
  import SquareTerminal from '@lucide/svelte/icons/square-terminal';
  import { link, nameOf, type Kind, type Session } from '$lib/link.svelte';
  import { ui } from '$lib/ui.svelte';
  import { cn } from '$lib/utils';
  import Runs from './Runs.svelte';
  import Badge from './ui/badge.svelte';
  import Button from './ui/button.svelte';

  // Whether the list of workspaces to start a session in is shown.
  let choosing = $state(false);

  function choose() {
    choosing = !choosing;
    if (choosing) link.askWorkspaces();
  }

  // What a workspace's row can start, the terminal first.
  const kinds: { kind: Kind; what: string; icon: typeof Bot }[] = [
    { kind: 'shell', what: 'terminal', icon: SquareTerminal },
    { kind: 'agent', what: 'Claude Code', icon: Bot },
  ];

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

<div class="@container flex h-full min-h-0 flex-col bg-sidebar">
  <header class="flex h-[calc(3.75rem+env(safe-area-inset-top))] shrink-0 items-center justify-between gap-1 border-b px-2.5 pt-[env(safe-area-inset-top)]">
    <div class="flex min-w-0 items-center gap-1.5">
      <Button
        variant="ghost"
        size="icon"
        class={cn('-ml-2 size-8 text-muted-foreground', !link.open && 'hidden md:inline-flex')}
        aria-label="Hide the sessions"
        onclick={() => ui.toggle()}>
        <PanelLeftClose class="size-[18px]" />
      </Button>
      <span class="text-base font-bold tracking-tight @max-[18rem]:hidden">crc</span>
    </div>
    <div class="flex items-center gap-2 @max-[18rem]:gap-1">
      {#if link.flows}<Runs />{/if}
      <Badge variant={status.variant}>
        <span class={cn('size-1.5 rounded-full bg-current', link.status !== 'connected' && 'animate-pulse')}></span>
        {status.text}
      </Badge>
      <Button
        variant={choosing ? 'secondary' : 'default'}
        size="icon"
        class="size-9"
        aria-label="New session"
        aria-expanded={choosing}
        disabled={link.status !== 'connected'}
        onclick={choose}>
        {#if choosing}<X />{:else}<Plus />{/if}
      </Button>
    </div>
  </header>

  {#if choosing}
    <div class="shrink-0 border-b bg-card/60 px-2 py-3">
      <h2 class="m-0 px-2 pb-1.5 text-[11px] font-medium tracking-wider text-muted-foreground uppercase">New in</h2>
      {#if link.workspaces === null}
        <div class="mx-2 h-9 animate-pulse rounded-md bg-muted/60" aria-hidden="true"></div>
      {:else}
        <ul class="m-0 flex max-h-56 list-none flex-col gap-0.5 overflow-y-auto p-0">
          {#each link.workspaces as workspace (workspace.key)}
            <li class="flex items-center justify-between gap-2 rounded-md py-1 pr-1 pl-2.5 text-sm">
              <span class="min-w-0 truncate">{workspace.name}</span>
              <span class="flex shrink-0 items-center gap-1">
                {#each kinds as { kind, what, icon: Icon } (kind)}
                  <Button
                    variant="ghost"
                    size="icon"
                    class="size-9 text-muted-foreground"
                    aria-label={`New ${what} in ${workspace.name}`}
                    disabled={link.starting !== null}
                    onclick={() => link.startIn(workspace, kind)}>
                    {#if link.starting?.key === workspace.key && link.starting.kind === kind}
                      <LoaderCircle class="animate-spin" />
                    {:else}
                      <Icon />
                    {/if}
                  </Button>
                {/each}
              </span>
            </li>
          {:else}
            <li class="px-2.5 py-2 text-sm text-muted-foreground">No workspaces in crc yet.</li>
          {/each}
        </ul>
      {/if}
      {#if link.refused}
        <p class="m-0 mx-2 mt-2 rounded-md border border-destructive/30 bg-destructive/10 px-2.5 py-1.5 text-xs text-destructive" role="alert">
          Not started: {link.refused}
        </p>
      {/if}
    </div>
  {/if}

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
                  onclick={() => {
                    link.look(row.session);
                    ui.drawer = false;
                  }}
                  class={cn(
                    'flex w-full items-center gap-3 rounded-xl px-3 py-3 text-left transition-colors outline-none focus-visible:ring-[3px] focus-visible:ring-ring/50',
                    on ? 'bg-accent text-accent-foreground ring-1 ring-inset ring-brand/20' : 'hover:bg-accent/50 active:bg-accent',
                  )}>
                  <span class={cn('flex size-9 shrink-0 items-center justify-center rounded-lg border', row.session.agent ? 'border-brand/25 bg-brand/10 text-brand' : 'bg-muted text-muted-foreground')}>
                    {#if row.session.agent}<Bot class="size-4" />{:else}<SquareTerminal class="size-4" />{/if}
                  </span>
                  <span class="flex min-w-0 flex-col">
                    <span class="truncate text-sm font-medium">{row.label}</span>
                    {#if row.session.permission}<span class="text-xs font-medium text-brand">Needs permission</span>{/if}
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
          <p class="m-0 text-xs text-muted-foreground">Start one with the + above, or start an agent in crc on the computer and it shows up here. Shells opened on the computer are listed only when the phone_shells setting is on.</p>
        </div>
      {/each}
    {/if}
  </nav>
</div>
