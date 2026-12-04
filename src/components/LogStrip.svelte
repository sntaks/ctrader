<script lang="ts">
  import { scale } from "svelte/transition";
  import { engine } from "../lib/engine.svelte";
  import { form } from "../lib/settings.svelte";

  const MAX_TILES = 60;

  const snapshot = $derived(engine.snapshot);
  /** No pattern while copying every master trade: no progress line, no highlight. */
  const activePattern = $derived(
    snapshot.running
      ? snapshot.patternEnabled
        ? snapshot.pattern
        : null
      : form.settings?.patternEnabled
        ? form.settings.pattern
        : null,
  );
  const pattern = $derived((activePattern ?? "").split(""));
  const log = $derived(snapshot.log.split("").filter(Boolean));
  const shown = $derived(log.slice(-MAX_TILES));
  const offset = $derived(log.length - shown.length);
  const progress = $derived(snapshot.running && activePattern ? snapshot.progress : 0);
  /** Outcomes the pattern still needs, drawn as empty slots after the newest result. */
  const needed = $derived(pattern.slice(progress));
  const matched = $derived(pattern.length > 0 && progress === pattern.length);
</script>

<section aria-labelledby="log-title" class="rounded-md border border-line bg-raised px-6 pt-4 pb-5">
  <div class="flex items-baseline justify-between gap-4">
    <h2 id="log-title" class="text-sm font-semibold">Master results</h2>
    {#if pattern.length}
      <p class="text-sm {matched ? 'font-medium text-match' : 'text-muted'}">
        {matched ? "Pattern matched: copying the master's next trade" : `${progress} of ${pattern.length} pattern results in place`}
      </p>
    {/if}
  </div>

  <!-- A tape that runs off to the left; the newest result sits on the right. -->
  <div class="mt-5 flex flex-col items-end gap-1.5 overflow-hidden [mask-image:linear-gradient(to_right,transparent,black_5rem)]">
    <!-- The pattern, lined up over the end of the log. -->
    <div class="flex {pattern.length ? 'rounded-[3px] border border-transparent' : ''}" aria-label="Pattern {pattern.join('')}">
      {#each pattern as digit, i (i)}
        <span
          class="flex h-7 w-8 items-center justify-center font-mono text-sm transition-colors duration-200
            {i < progress ? 'rounded-[2px] bg-match/15 font-medium text-match' : 'text-muted'}"
        >
          {digit}
        </span>
      {/each}
    </div>

    <!-- The master's settled results since the last match, newest on the right. -->
    <div
      class="flex {shown.length + needed.length ? 'rounded-[3px] border border-line bg-canvas' : ''}"
      aria-label="Master results {log.join('') || 'none yet'}"
    >
      {#each shown as digit, i (offset + i)}
        <span
          in:scale={{ duration: 160, start: 0.7 }}
          class="flex h-10 w-8 shrink-0 items-center justify-center border-l border-line font-mono text-base first:border-l-0
            {i >= shown.length - progress
            ? 'bg-match/15 font-medium text-match shadow-[inset_0_2px_0_var(--c-match)]'
            : digit === '1'
              ? 'text-win'
              : 'text-loss'}"
          title={digit === "1" ? "Win" : "Loss"}
        >
          {digit}
        </span>
      {/each}
      {#each needed as digit, i (`next-${i}`)}
        <span class="flex h-10 w-8 shrink-0 items-center justify-center border-l border-dashed border-line bg-raised font-mono text-sm text-muted first:border-l-0">
          {digit}
        </span>
      {/each}
    </div>
  </div>

  {#if log.length === 0}
    <p class="mt-3 text-right text-sm text-muted">
      {snapshot.running ? "Waiting for the master's next settled trade." : "Start a session to record the master's results here."}
    </p>
  {/if}
</section>
