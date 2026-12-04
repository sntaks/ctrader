<script lang="ts">
  import { events, type SessionStopped, type StopReason } from "../lib/bindings";

  let dialog: HTMLDialogElement;
  let stopped = $state<SessionStopped | null>(null);

  const wording: Record<StopReason, (stats: SessionStopped["stats"]) => string> = {
    user: () => "Session stopped",
    takeProfit: (stats) => `Take profit reached: ${(stats.profit ?? 0) > 0 ? "+" : ""}${(stats.profit ?? 0).toFixed(2)}`,
    stopLoss: () => "Stop loss reached",
    maxTrades: () => "Max trades reached",
    maxWins: () => "Max wins reached",
    maxLosses: () => "Max losses reached",
    maxMartingale: () => "Martingale limit reached",
    connectionLost: () => "Connection lost",
  };

  events.sessionStopped.listen(({ payload }) => {
    stopped = payload;
    dialog.showModal();
  });
</script>

<dialog
  bind:this={dialog}
  class="m-auto w-[24rem] rounded-lg border border-line bg-canvas p-6 text-ink shadow-2xl backdrop:bg-black/50"
  aria-labelledby="stop-title"
>
  <h2 id="stop-title" class="text-lg font-semibold">{stopped ? wording[stopped.reason](stopped.stats) : ""}</h2>
  {#if stopped}
    <p class="mt-2 text-sm text-muted">
      {stopped.stats.trades} trades · {stopped.stats.wins} won · {stopped.stats.losses} lost
    </p>
  {/if}
  <div class="mt-6 flex justify-end">
    <button class="btn" onclick={() => dialog.close()}>OK</button>
  </div>
</dialog>
