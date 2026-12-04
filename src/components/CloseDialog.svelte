<script lang="ts">
  import { commands, events } from "../lib/bindings";
  import { engine, tradeInFlight } from "../lib/engine.svelte";

  let dialog: HTMLDialogElement;
  const open = $derived(tradeInFlight(engine.snapshot));
  const openCount = $derived(engine.snapshot.openCount);

  events.closeBlocked.listen(() => dialog.showModal());
</script>

<dialog
  bind:this={dialog}
  class="m-auto w-[28rem] rounded-lg border border-line bg-canvas p-6 text-ink shadow-2xl backdrop:bg-black/50"
  aria-labelledby="close-title"
>
  <h2 id="close-title" class="text-lg font-semibold">{open ? `${openCount} ${openCount === 1 ? "trade" : "trades"} still open` : "A session is running"}</h2>
  <p class="mt-2 text-sm text-muted">
    {open
      ? "Stop copying and close once they settle, or close now. A trade left open still settles on Deriv, but its result won't be recorded here."
      : "Closing stops the session. No trade is open."}
  </p>
  <div class="mt-6 flex flex-wrap justify-end gap-2">
    <button class="btn" onclick={() => dialog.close()}>Keep running</button>
    {#if open}
      <button class="btn" onclick={() => commands.quitNow()}>Close now</button>
    {/if}
    <button class="rounded-md bg-loss px-4 py-1.5 text-sm font-semibold text-white" onclick={() => (dialog.close(), commands.stopAndQuit())}>
      {open ? "Stop and close after they settle" : "Stop and close"}
    </button>
  </div>
</dialog>
