<script lang="ts">
  import { engine, phaseLabel } from "../lib/engine.svelte";

  const snapshot = $derived(engine.snapshot);
  const tiles = $derived(snapshot.log.slice(-60).split(""));
  /** The tail of the log that matches the start of the pattern. */
  const highlightFrom = $derived(tiles.length - snapshot.progress);
</script>

<section class="space-y-3">
  <div class="flex items-center gap-3 text-sm">
    <span class="font-medium">{phaseLabel[snapshot.phase]}</span>
    {#if snapshot.pattern}
      <span class="text-zinc-500">Pattern</span>
      <span class="font-mono tracking-widest">
        {#each snapshot.pattern.split("") as digit, i (i)}
          <span class={i < snapshot.progress ? "font-bold text-sky-500" : "text-zinc-400"}>{digit}</span>
        {/each}
      </span>
    {/if}
  </div>

  <div class="flex min-h-10 flex-wrap gap-1">
    {#each tiles as digit, i (i)}
      <span
        class="flex size-7 items-center justify-center rounded text-xs font-semibold text-white transition-transform
          {digit === '1' ? 'bg-emerald-600' : 'bg-red-600'}
          {i >= highlightFrom ? 'ring-2 ring-sky-400 ring-offset-1 ring-offset-zinc-50 dark:ring-offset-zinc-950' : ''}"
      >
        {digit}
      </span>
    {:else}
      <span class="text-sm text-zinc-500">{snapshot.running ? "Waiting for the master's next settled trade…" : "The master log appears here once a session starts."}</span>
    {/each}
  </div>

  {#if snapshot.notice}
    <p class="text-sm text-amber-600 dark:text-amber-400">{snapshot.notice}</p>
  {/if}

  <dl class="grid grid-cols-5 gap-2 text-sm">
    {#each [["Matches", snapshot.stats.matches], ["Trades", snapshot.stats.trades], ["Wins", snapshot.stats.wins], ["Losses", snapshot.stats.losses], ["Net P/L", (snapshot.stats.profit ?? 0).toFixed(2)]] as [label, value] (label)}
      <div class="rounded-md bg-zinc-100 px-3 py-2 dark:bg-zinc-900">
        <dt class="text-xs text-zinc-500">{label}</dt>
        <dd class="tabular-nums font-medium">{value}</dd>
      </div>
    {/each}
  </dl>
</section>
