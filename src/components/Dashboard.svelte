<script lang="ts">
  import { onDestroy, onMount } from "svelte";
  import { commands, events, type DashboardSummary, type PeriodStats, type StopReason } from "../lib/bindings";
  import { connections, errorMessage, formatMoney } from "../lib/connections.svelte";
  import { dayTime, signedMoney } from "../lib/format";
  import { stopWording } from "../lib/stopReason";

  let summary = $state<DashboardSummary | null>(null);
  let error = $state("");
  let unlisten: (() => void) | undefined;
  let destroyed = false;

  /** Results are per follower account, so demo and real money never mix. */
  const account = $derived(connections.follower.accountId);
  const currency = $derived(summary?.currency ?? connections.follower.currency ?? "");

  async function refresh() {
    const asked = account;
    if (!asked) {
      summary = null;
      error = "";
      return;
    }
    try {
      const result = await commands.dashboardSummary(asked);
      if (asked !== account) return;
      summary = result;
      error = "";
    } catch (e) {
      if (asked === account) error = errorMessage(e);
    }
  }

  $effect(() => {
    void account;
    refresh();
  });

  onMount(() => {
    events.matchChanged
      .listen(({ payload }) => {
        if (payload.status === "won" || payload.status === "lost") refresh();
      })
      .then((off) => (destroyed ? off() : (unlisten = off)));
  });
  onDestroy(() => {
    destroyed = true;
    unlisten?.();
  });

  const winRate = (s: PeriodStats) => (s.wins + s.losses === 0 ? "—" : `${((s.wins / (s.wins + s.losses)) * 100).toFixed(1)}%`);
  const tone = (n: number | null) => (n == null ? "" : n > 0 ? "text-win" : n < 0 ? "text-loss" : "");

  function length(start: number | null, end: number | null) {
    if (start == null || end == null) return "—";
    const total = Math.max(0, Math.floor((end - start) / 1000));
    return [Math.floor(total / 3600), Math.floor(total / 60) % 60, total % 60].map((n) => String(n).padStart(2, "0")).join(":");
  }

  function reason(code: string | null, profit: number | null) {
    if (code == null) return "—";
    return code in stopWording ? stopWording[code as StopReason](profit) : code;
  }
</script>

<main class="min-w-0 flex-1 space-y-8 overflow-y-auto px-8 py-7">
  <h2 class="text-lg font-semibold">Dashboard</h2>
  {#if error}<p class="error">{error}</p>{/if}

  <section class="space-y-2" aria-labelledby="balances-title">
    <h3 id="balances-title" class="text-sm font-semibold">Balances</h3>
    <dl class="flex flex-wrap gap-x-8 gap-y-2">
      {#each [["Master", connections.master], ["Follower", connections.follower]] as const as [label, c] (label)}
        <div>
          <dt class="hint">{label}</dt>
          <dd class="font-mono text-xl">{formatMoney(c.balance, c.currency)}</dd>
        </div>
      {/each}
    </dl>
  </section>

  {#if !account}
    <p class="text-sm text-muted">Choose a follower account to see its results.</p>
  {:else if summary}
    <section class="space-y-2" aria-labelledby="results-title">
      <h3 id="results-title" class="text-sm font-semibold">Results</h3>
      <div class="flex flex-wrap gap-x-12 gap-y-4">
        {#each [["Today", summary.today], ["All time", summary.allTime]] as const as [label, s] (label)}
          <dl class="flex flex-wrap gap-x-8 gap-y-2">
            <div>
              <dt class="hint">{label} profit</dt>
              <dd class="font-mono text-xl {tone(s.profit)}">{signedMoney(s.profit ?? 0)} <span class="text-sm text-muted">{currency}</span></dd>
            </div>
            <div>
              <dt class="hint">Win rate</dt>
              <dd class="font-mono text-xl">{winRate(s)}</dd>
            </div>
            <div>
              <dt class="hint">Trades</dt>
              <dd class="font-mono text-xl">{s.trades}</dd>
            </div>
          </dl>
        {/each}
      </div>
    </section>

    <section class="space-y-2" aria-labelledby="sessions-title">
      <h3 id="sessions-title" class="text-sm font-semibold">Recent sessions</h3>
      <div class="overflow-x-auto">
        <table class="w-full min-w-[40rem] text-left text-sm">
          <thead class="text-xs text-muted">
            <tr class="border-b border-line">
              <th class="py-2 pr-3 font-normal">Start</th>
              <th class="pr-3 font-normal">Length</th>
              <th class="pr-3 font-normal">Stop reason</th>
              <th class="pr-3 text-right font-normal">Trades</th>
              <th class="text-right font-normal">Profit{currency ? ` (${currency})` : ""}</th>
            </tr>
          </thead>
          <tbody>
            {#each summary.recentSessions as s, i (s.id ?? `row-${i}`)}
              <tr class="border-b border-line/60 transition-colors hover:bg-raised">
                <td class="py-2 pr-3 font-mono text-muted">{dayTime(s.startedAt) || "—"}</td>
                <td class="pr-3 font-mono">{length(s.startedAt, s.endedAt ?? null)}</td>
                <td class="pr-3">{reason(s.stopReason ?? null, s.profit)}</td>
                <td class="pr-3 text-right font-mono">{s.trades}</td>
                <td class="text-right font-mono {tone(s.profit)}">{signedMoney(s.profit ?? 0)}</td>
              </tr>
            {:else}
              <tr><td colspan="5" class="py-6 text-center text-muted">Sessions appear here.</td></tr>
            {/each}
          </tbody>
        </table>
      </div>
    </section>
  {/if}
</main>
