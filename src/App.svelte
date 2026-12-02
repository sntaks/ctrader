<script lang="ts">
  import ConnectionChip from "./components/ConnectionChip.svelte";
  import MasterLog from "./components/MasterLog.svelte";
  import MatchTable from "./components/MatchTable.svelte";
  import SessionPanel from "./components/SessionPanel.svelte";
  import TokenPanel from "./components/TokenPanel.svelte";
  import { connections, watchConnections } from "./lib/connections.svelte";
  import { engine, watchEngine } from "./lib/engine.svelte";

  let session: SessionPanel;
  const running = $derived(engine.snapshot.running);
  const ready = $derived(connections.master.status === "connected" && connections.follower.status === "connected");

  watchConnections();
  watchEngine();
</script>

<div class="flex h-full flex-col">
  <header class="flex items-center gap-3 border-b border-zinc-200 px-4 py-2 dark:border-zinc-800">
    <h1 class="mr-auto text-sm font-semibold">Deriv Copy Trader</h1>
    <ConnectionChip connection={connections.master} />
    <ConnectionChip connection={connections.follower} />
    <button
      class="rounded-lg px-5 py-1.5 text-sm font-semibold text-white disabled:opacity-40
        {running ? 'bg-red-600 hover:bg-red-500' : 'bg-emerald-600 hover:bg-emerald-500'}"
      disabled={!running && !ready}
      title={!running && !ready ? "Connect both accounts first" : ""}
      onclick={() => session.toggle()}
    >
      {running ? "Stop" : "Start"}
    </button>
  </header>

  <div class="flex min-h-0 flex-1">
    <aside class="w-80 shrink-0 space-y-6 overflow-y-auto border-r border-zinc-200 p-4 dark:border-zinc-800">
      <TokenPanel role="master" />
      <TokenPanel role="follower" />
      <SessionPanel bind:this={session} />
    </aside>
    <main class="flex min-w-0 flex-1 flex-col gap-6 overflow-y-auto p-6">
      <MasterLog />
      <section class="space-y-2">
        <h3 class="text-xs font-semibold uppercase tracking-wide text-zinc-500">Match history</h3>
        <MatchTable />
      </section>
    </main>
  </div>
</div>
