<script lang="ts">
  import ConnectionChip from "./components/ConnectionChip.svelte";
  import TokenPanel from "./components/TokenPanel.svelte";
  import { connections, watchConnections } from "./lib/connections.svelte";

  watchConnections();
</script>

<div class="flex h-full flex-col">
  <header class="flex items-center gap-3 border-b border-zinc-200 px-4 py-2 dark:border-zinc-800">
    <h1 class="mr-auto text-sm font-semibold">Deriv Copy Trader</h1>
    <ConnectionChip connection={connections.master} />
    <ConnectionChip connection={connections.follower} />
  </header>

  <div class="flex min-h-0 flex-1">
    <aside class="w-80 shrink-0 space-y-6 overflow-y-auto border-r border-zinc-200 p-4 dark:border-zinc-800">
      <TokenPanel role="master" />
      <TokenPanel role="follower" />
    </aside>
    <main class="flex flex-1 items-center justify-center text-sm text-zinc-500">
      Connect both accounts to continue.
    </main>
  </div>
</div>
