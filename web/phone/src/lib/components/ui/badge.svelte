<script lang="ts" module>
  import { tv, type VariantProps } from 'tailwind-variants';

  export const badgeVariants = tv({
    base: 'inline-flex w-fit shrink-0 items-center gap-1.5 rounded-full border px-2 py-0.5 text-[11px] font-medium whitespace-nowrap [&_svg]:size-3',
    variants: {
      variant: {
        outline: 'text-muted-foreground',
        ok: 'border-ok/25 bg-ok/10 text-ok',
        warn: 'border-warn/25 bg-warn/10 text-warn',
        bad: 'border-destructive/30 bg-destructive/10 text-destructive',
      },
    },
    defaultVariants: { variant: 'outline' },
  });

  type Variants = VariantProps<typeof badgeVariants>;
</script>

<script lang="ts">
  import type { Snippet } from 'svelte';
  import { cn } from '$lib/utils';

  let { class: className, variant = 'outline', children }: { class?: string; variant?: Variants['variant']; children?: Snippet } = $props();
</script>

<span class={cn(badgeVariants({ variant }), className)}>{@render children?.()}</span>
