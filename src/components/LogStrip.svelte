<script lang="ts">
  import { scale } from "svelte/transition";
  import { engine } from "../lib/engine.svelte";
  import { form } from "../lib/settings.svelte";

  const MAX_TILES = 60;

  const snapshot = $derived(engine.snapshot);
  const pattern = $derived((snapshot.pattern ?? form.settings?.pattern ?? "").split(""));
  const log = $derived(snapshot.log.split("").filter(Boolean));
  const shown = $derived(log.slice(-MAX_TILES));
  const offset = $derived(log.length - shown.length);
  const progress = $derived(snapshot.pattern ? snapshot.progress : 0);
  /** Outcomes the pattern still needs, drawn as empty slots after the newest result. */
  const needed = $derived(pattern.slice(progress));
  const matched = $derived(pattern.length > 0 && progress === pattern.length);
</script>

<section aria-labelledby="log-title" class="rounded-lg border border-line bg-raised px-6 pt-4 pb-6">
  <div class="flex items-baseline justify-between">
    <h2 id="log-title" class="text-sm font-semibold">Master results</h2>
    {#if pattern.length}
      <p class="text-sm {matched ? 'text-match' : 'text-muted'}">
        {matched ? "Pattern matched: copying the master's next trade" : `${progress} of ${pattern.length} pattern results in place`}
      </p>
    {/if}
  </div>

  <div class="mt-5 flex flex-col items-end gap-2 overflow-hidden">
    <!-- The pattern, lined up over the end of the log. -->
    <div class="flex gap-1.5" aria-label="Pattern {pattern.join('')}">
      {#each pattern as digit, i (i)}
        <span
          class="flex size-10 items-center justify-center rounded-md border-2 text-base font-semibold transition-colors duration-200
            {i < progress ? 'border-match bg-match/15 text-match' : 'border-line text-muted'}"
        >
          {digit}
        </span>
      {/each}
    </div>

    <!-- The master's settled results since the last match, newest on the right. -->
    <div class="flex gap-1.5" aria-label="Master results {log.join('') || 'none yet'}">
      {#each shown as digit, i (offset + i)}
        <span
          in:scale={{ duration: 160, start: 0.6 }}
          class="flex size-10 shrink-0 items-center justify-center rounded-md text-base font-semibold text-white
            {digit === '1' ? 'bg-win' : 'bg-loss'}
            {i >= shown.length - progress ? 'ring-2 ring-match ring-offset-2 ring-offset-raised' : ''}"
          title={digit === "1" ? "Win" : "Loss"}
        >
          {digit}
        </span>
      {/each}
      {#each needed as digit, i (`next-${i}`)}
        <span class="flex size-10 shrink-0 items-center justify-center rounded-md border border-dashed border-line text-sm text-muted/50">
          {digit}
        </span>
      {/each}
    </div>
  </div>

  {#if log.length === 0}
    <p class="mt-4 text-right text-sm text-muted">
      {snapshot.running ? "Waiting for the master's next settled trade." : "Start a session to record the master's results here."}
    </p>
  {/if}
</section>
