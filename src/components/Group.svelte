<script lang="ts">
  import type { Snippet } from "svelte";

  let { title, open = true, children }: { title: string; open?: boolean; children: Snippet } = $props();
</script>

<details class="group border-b border-line py-3 last:border-b-0" {open}>
  <summary class="flex cursor-pointer list-none items-center justify-between text-sm font-semibold select-none">
    {title}
    <svg class="size-4 text-muted transition-transform group-open:rotate-180" viewBox="0 0 16 16" aria-hidden="true">
      <path d="M4 6l4 4 4-4" fill="none" stroke="currentColor" stroke-width="1.5" />
    </svg>
  </summary>
  <div class="mt-3 space-y-3">
    {@render children()}
  </div>
</details>
