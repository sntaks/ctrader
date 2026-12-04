<script lang="ts">
  import { events, type SessionStopped } from "../lib/bindings";
  import { stopWording } from "../lib/stopReason";

  let dialog: HTMLDialogElement;
  let stopped = $state<SessionStopped | null>(null);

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
  <h2 id="stop-title" class="text-lg font-semibold">{stopped ? stopWording[stopped.reason](stopped.stats.profit) : ""}</h2>
  {#if stopped}
    <p class="mt-2 text-sm text-muted">
      {stopped.stats.trades} trades · {stopped.stats.wins} won · {stopped.stats.losses} lost
    </p>
  {/if}
  <div class="mt-6 flex justify-end">
    <button class="btn" onclick={() => dialog.close()}>OK</button>
  </div>
</dialog>
