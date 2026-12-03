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
  const money = (n: number | null | undefined) => (n == null ? "" : `${n > 0 ? "+" : ""}${n.toFixed(2)}`);
</script>

<table class="w-full text-left text-sm">
  <thead class="text-xs text-muted">
    <tr class="border-b border-line">
      <th class="py-2 font-normal">Time</th>
      <th class="font-normal">Symbol</th>
      <th class="font-normal">Master log</th>
      <th class="text-right font-normal">Stake</th>
      <th class="pl-6 font-normal">Result</th>
      <th class="text-right font-normal">Profit</th>
    </tr>
  </thead>
  <tbody>
    {#each engine.matches as m (m.matchId)}
      {@const [label, tone] = result[m.status]}
      <tr class="border-b border-line/60">
        <td class="py-2 text-muted">{time(m.matchedAt)}</td>
        <td>{m.symbol} <span class="text-xs text-muted">{m.contractType}</span></td>
        <td class="tracking-[0.15em]">{m.logSnapshot}</td>
        <td class="text-right">{(m.stake ?? 0).toFixed(2)}</td>
        <td class="pl-6 {tone}" title={m.message ?? ""}>
          {label}{#if m.message}<span class="ml-1 text-muted">ⓘ</span>{/if}
        </td>
        <td class="text-right {m.profit == null ? '' : m.profit > 0 ? 'text-win' : 'text-loss'}">{money(m.profit)}</td>
      </tr>
    {:else}
      <tr><td colspan="6" class="py-6 text-center text-muted">Copied trades appear here.</td></tr>
    {/each}
  </tbody>
</table>
