<script lang="ts">
  import type { MatchRecord } from "../lib/bindings";
  import { engine } from "../lib/engine.svelte";

  const result: Record<MatchRecord["status"], [string, string]> = {
    buySent: ["Buying", "text-muted"],
    buyUnknown: ["Checking", "text-match"],
    open: ["Open", "text-match"],
    won: ["Won", "text-win"],
    lost: ["Lost", "text-loss"],
    buyFailed: ["Not bought", "text-loss"],
  };
  /** Time only for today's trades; older ones get their date too. */
  function time(ms: number | null) {
    if (!ms) return "";
    const at = new Date(ms);
    return at.toDateString() === new Date().toDateString()
      ? at.toLocaleTimeString()
      : at.toLocaleString(undefined, { dateStyle: "medium", timeStyle: "short" });
  }
  const dash = "—";
  const money = (n: number | null | undefined) => (n == null ? "" : `${n > 0 ? "+" : ""}${n.toFixed(2)}`);
</script>

<div class="overflow-x-auto">
  <table class="w-full min-w-[56rem] text-left text-sm">
    <thead class="text-xs text-muted">
      <tr class="border-b border-line">
        <th class="py-2 pr-3 font-normal">#</th>
        <th class="pr-3 font-normal">Time</th>
        <th class="pr-3 font-normal">Market</th>
        <th class="pr-3 font-normal">Type/Barrier</th>
        <th class="pr-3 font-normal">Duration</th>
        <th class="text-right font-normal">Stake</th>
        <th class="text-right font-normal">Payout</th>
        <th class="text-right font-normal">Profit</th>
        <th class="pl-6 font-normal">Status</th>
      </tr>
    </thead>
    <tbody>
      {#each engine.matches as m, i (m.matchId)}
        {@const [label, tone] = result[m.status]}
        <tr class="border-b border-line/60" title={m.longcode ?? ""}>
          <td class="py-2 pr-3 text-muted">{engine.matches.length - i}</td>
          <td class="pr-3 text-muted">{time(m.matchedAt) || dash}</td>
          <td class="pr-3">{m.symbol}</td>
          <td class="pr-3">{m.contractType}{m.barrier ? ` ${m.barrier}` : ""}</td>
          <td class="pr-3">{m.duration == null ? dash : `${m.duration}${m.durationUnit ?? ""}`}</td>
          <td class="text-right">{m.stake == null ? dash : m.stake.toFixed(2)}</td>
          <td class="text-right">{m.payout == null ? dash : m.payout.toFixed(2)}</td>
          <td class="text-right {m.profit == null ? '' : m.profit > 0 ? 'text-win' : 'text-loss'}">{money(m.profit) || dash}</td>
          <td class="pl-6 {tone}" title={m.message ?? ""}>
            {#if m.status === "open"}<span class="mr-1.5 inline-block size-2 animate-pulse rounded-full bg-match align-middle" aria-hidden="true"></span>{/if}{label}{#if m.message}<span class="ml-1 text-muted">ⓘ</span>{/if}
          </td>
        </tr>
      {:else}
        <tr><td colspan="9" class="py-6 text-center text-muted">Copied trades appear here.</td></tr>
      {/each}
    </tbody>
  </table>
</div>
