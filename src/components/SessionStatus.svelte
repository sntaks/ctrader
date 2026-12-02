<script lang="ts">
  import type { Limits } from "../lib/bindings";
  import { engine, phaseLabel } from "../lib/engine.svelte";
  import { form } from "../lib/settings.svelte";

  const snapshot = $derived(engine.snapshot);
  const stats = $derived(snapshot.stats);
  const profit = $derived(stats.profit ?? 0);
  const limits = $derived<Limits | null>(form.settings?.limits ?? null);

  const dot: Record<string, string> = {
    idle: "bg-muted",
    stopped: "bg-muted",
    armed: "bg-win",
    buySent: "bg-match animate-pulse",
    buyUnknown: "bg-match animate-pulse",
    open: "bg-match",
  };

  /** The auto-stop limits that are set, with how far the session has come. */
  const progress = $derived.by(() => {
    if (!limits) return [];
    const rows: { label: string; value: number; limit: number }[] = [];
    if (limits.maxWins) rows.push({ label: "wins", value: stats.wins, limit: limits.maxWins });
    if (limits.maxLosses) rows.push({ label: "losses", value: stats.losses, limit: limits.maxLosses });
    if (limits.maxTrades) rows.push({ label: "trades", value: stats.trades, limit: limits.maxTrades });
    if (limits.takeProfit) rows.push({ label: "take profit", value: Math.max(profit, 0), limit: limits.takeProfit });
    if (limits.stopLoss) rows.push({ label: "stop loss", value: Math.max(-profit, 0), limit: limits.stopLoss });
    return rows;
  });
</script>

<section class="space-y-4">
  <div class="flex items-center gap-2.5">
    <span class="size-2.5 rounded-full {dot[snapshot.phase]}"></span>
    <span class="text-base font-medium">{phaseLabel[snapshot.phase]}</span>
    {#if snapshot.notice}
      <span class="h-4 w-px bg-line"></span>
      <span class="truncate text-sm text-ink/80" title={snapshot.notice}>{snapshot.notice}</span>
    {/if}
  </div>

  <dl class="flex flex-wrap gap-x-8 gap-y-2">
    {#each [["Matches", stats.matches], ["Won", stats.wins], ["Lost", stats.losses]] as [label, value] (label)}
      <div>
        <dt class="hint">{label}</dt>
        <dd class="text-xl font-medium">{value}</dd>
      </div>
    {/each}
    <div>
      <dt class="hint">Net</dt>
      <dd class="text-xl font-medium {profit > 0 ? 'text-win' : profit < 0 ? 'text-loss' : ''}">
        {profit > 0 ? "+" : ""}{profit.toFixed(2)}
      </dd>
    </div>
  </dl>

  {#if progress.length}
    <div class="grid max-w-xl grid-cols-[auto_1fr_auto] items-center gap-x-3 gap-y-1.5 text-sm">
      {#each progress as row (row.label)}
        <span class="text-muted">Stop at {row.limit} {row.label}</span>
        <span class="h-1.5 overflow-hidden rounded-full bg-line">
          <span
            class="block h-full rounded-full bg-match transition-[width] duration-300"
            style="width: {Math.min(100, (row.value / row.limit) * 100)}%"
          ></span>
        </span>
        <span>{Number.isInteger(row.value) ? row.value : row.value.toFixed(2)}</span>
      {/each}
    </div>
  {/if}
</section>
