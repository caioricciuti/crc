<script lang="ts" module>
  import { tv, type VariantProps } from 'tailwind-variants';

  export const buttonVariants = tv({
    base: "inline-flex shrink-0 items-center justify-center gap-2 rounded-md text-sm font-medium whitespace-nowrap transition-[color,background-color,transform,border-color] duration-150 active:scale-[0.97] outline-none select-none focus-visible:ring-[3px] focus-visible:ring-ring/50 disabled:pointer-events-none disabled:opacity-50 [&_svg]:pointer-events-none [&_svg]:shrink-0 [&_svg:not([class*='size-'])]:size-4",
    variants: {
      variant: {
        default: 'bg-primary text-primary-foreground hover:bg-primary/90 active:bg-primary/80',
        outline: 'border bg-card hover:bg-accent hover:text-accent-foreground active:bg-accent',
        secondary: 'bg-secondary text-secondary-foreground hover:bg-secondary/80',
        ghost: 'hover:bg-accent hover:text-accent-foreground active:bg-accent',
      },
      size: {
        default: 'h-9 px-4',
        sm: 'h-8 gap-1.5 rounded-md px-3 text-xs',
        icon: 'size-9',
        key: 'h-10 min-w-11 rounded-md px-2.5 font-mono text-xs',
      },
    },
    defaultVariants: { variant: 'default', size: 'default' },
  });

  type Variants = VariantProps<typeof buttonVariants>;
</script>

<script lang="ts">
  import type { Snippet } from 'svelte';
  import type { HTMLButtonAttributes } from 'svelte/elements';
  import { cn } from '$lib/utils';

  type Props = HTMLButtonAttributes & {
    variant?: Variants['variant'];
    size?: Variants['size'];
    children?: Snippet;
  };

  let { class: className, variant = 'default', size = 'default', type = 'button', children, ...rest }: Props = $props();
</script>

<button {type} class={cn(buttonVariants({ variant, size }), className as string | undefined)} {...rest}>
  {@render children?.()}
</button>
