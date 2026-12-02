<script lang="ts">
  import { engine } from "../lib/engine.svelte";
  import type { MatchRecord } from "../lib/bindings";

  const statusLabel: Record<MatchRecord["status"], string> = {
    buySent: "Buying",
    buyUnknown: "Checking",
    open: "Open",
    won: "Won",
    lost: "Lost",
    buyFailed: "Failed",
  };
  const time = (ms: number | null) => (ms ? new Date(ms).toLocaleTimeString() : "");
</script>

<table class="w-full text-left text-sm">
  <thead class="text-xs text-zinc-500">
    <tr>
      <th class="py-1 font-normal">Time</th>
      <th class="font-normal">Symbol</th>
      <th class="font-normal">Log</th>
      <th class="font-normal">Stake</th>
      <th class="font-normal">Result</th>
      <th class="text-right font-normal">Profit</th>
    </tr>
  </thead>
  <tbody>
    {#each engine.matches as m (m.matchId)}
      <tr class="border-t border-zinc-200 dark:border-zinc-800" title={m.message ?? ""}>
        <td class="py-1.5 tabular-nums">{time(m.matchedAt)}</td>
        <td>{m.symbol} <span class="text-xs text-zinc-500">{m.contractType}</span></td>
        <td class="font-mono text-xs">{m.logSnapshot}</td>
        <td class="tabular-nums">{(m.stake ?? 0).toFixed(2)}</td>
        <td class={m.status === "won" ? "text-emerald-500" : m.status === "lost" || m.status === "buyFailed" ? "text-red-500" : ""}>
          {statusLabel[m.status]}
        </td>
        <td class="text-right tabular-nums">{m.profit == null ? "" : m.profit.toFixed(2)}</td>
      </tr>
    {:else}
      <tr><td colspan="6" class="py-4 text-center text-zinc-500">No matches yet.</td></tr>
    {/each}
  </tbody>
</table>
