<script lang="ts">
  import { commands, type Limits } from "../lib/bindings";
  import { errorMessage } from "../lib/connections.svelte";
  import { engine, stateLabel } from "../lib/engine.svelte";
  import { form } from "../lib/settings.svelte";

  const snapshot = $derived(engine.snapshot);
  const stats = $derived(snapshot.stats);
  const profit = $derived(stats.profit ?? 0);
  const limits = $derived<Limits | null>(form.settings?.limits ?? null);

  let now = $state(Date.now());
  let actionError = $state("");

  $effect(() => {
    if (snapshot.startedAt == null || !snapshot.running) return;
    now = Date.now();
    const timer = setInterval(() => (now = Date.now()), 1000);
    return () => clearInterval(timer);
  });

  /** hh:mm:ss since the session started. */
  const elapsed = $derived.by(() => {
    if (snapshot.startedAt == null) return null;
    const total = Math.max(0, Math.floor((now - snapshot.startedAt) / 1000));
    return [Math.floor(total / 3600), Math.floor(total / 60) % 60, total % 60].map((n) => String(n).padStart(2, "0")).join(":");
  });

  const canPause = $derived(snapshot.state === "armed" || snapshot.state === "paused");

  async function togglePause() {
    actionError = "";
    try {
      if (snapshot.state === "paused") await commands.resume();
      else await commands.pause();
    } catch (e) {
      actionError = errorMessage(e);
    }
  }

  const dot: Record<string, string> = {
    idle: "bg-muted",
    stopped: "bg-muted",
    armed: "bg-win",
    paused: "bg-muted",
    stopping: "bg-match animate-pulse",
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
    <span class="size-2 rounded-full {dot[snapshot.state]}"></span>
    <span class="text-base font-medium">{stateLabel[snapshot.state]}</span>
    {#if snapshot.notice}
      <span class="h-4 w-px bg-line"></span>
      <span class="truncate text-sm text-ink/80" title={snapshot.notice}>{snapshot.notice}</span>
    {/if}
    {#if snapshot.running}
      {#if elapsed}<span class="ml-auto font-mono text-sm text-muted" aria-label="Running time">{elapsed}</span>{/if}
      {#if canPause}
        <button class="btn {elapsed ? '' : 'ml-auto'}" onclick={togglePause}>{snapshot.state === "paused" ? "Resume" : "Pause"}</button>
      {/if}
    {/if}
  </div>
  {#if actionError}<p class="error">{actionError}</p>{/if}

  <dl class="flex flex-wrap gap-y-3 border-y border-line py-3">
    {#each [["Trades", stats.trades], ["Won", stats.wins], ["Lost", stats.losses]] as [label, value] (label)}
      <div class="border-r border-line pr-6 pl-6 first:pl-0">
        <dt class="hint">{label}</dt>
        <dd class="font-mono text-xl">{value}</dd>
      </div>
    {/each}
    <div class="border-r border-line px-6">
      <dt class="hint">Profit</dt>
      <dd class="font-mono text-xl {profit > 0 ? 'text-win' : profit < 0 ? 'text-loss' : ''}">
        {profit > 0 ? "+" : ""}{profit.toFixed(2)}
      </dd>
    </div>
    <div class="px-6">
      <dt class="hint">Open</dt>
      <dd class="font-mono text-xl">{snapshot.openCount}/{snapshot.maxOpen}</dd>
    </div>
  </dl>

  {#if progress.length}
    <div class="grid max-w-xl grid-cols-[auto_1fr_auto] items-center gap-x-3 gap-y-1.5 text-sm">
      {#each progress as row (row.label)}
        <span class="text-muted">Stop at {row.limit} {row.label}</span>
        <span class="h-1 overflow-hidden rounded-[1px] bg-line">
          <span
            class="block h-full bg-match transition-[width] duration-300 ease-out"
            style="width: {Math.min(100, (row.value / row.limit) * 100)}%"
          ></span>
        </span>
        <span class="text-right font-mono">{Number.isInteger(row.value) ? row.value : row.value.toFixed(2)}</span>
      {/each}
    </div>
  {/if}
</section>
