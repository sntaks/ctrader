<script lang="ts">
  import { commands, type FieldError, type SessionSettings } from "../lib/bindings";
  import { errorMessage } from "../lib/connections.svelte";
  import { engine } from "../lib/engine.svelte";

  let settings = $state<SessionSettings | null>(null);
  let fieldErrors = $state<FieldError[]>([]);
  let error = $state<string | null>(null);
  let busy = $state(false);

  const running = $derived(engine.snapshot.running);
  const fieldError = (field: string) => fieldErrors.find((e) => e.field === field)?.message;

  commands.loadSettings().then((loaded) => (settings = loaded));

  /** Empty inputs mean "no limit". */
  const optional = (value: unknown) => (value === "" || value == null ? null : Number(value));

  export async function toggle() {
    if (!settings || busy) return;
    if (running) {
      await commands.stopSession();
      return;
    }
    busy = true;
    error = null;
    fieldErrors = [];
    try {
      await commands.startSession($state.snapshot(settings));
    } catch (e) {
      const ui = e as { fields?: FieldError[] };
      fieldErrors = ui.fields ?? [];
      error = fieldErrors.length ? null : errorMessage(e);
    } finally {
      busy = false;
    }
  }
</script>

{#if settings}
  <section class="space-y-3">
    <div class="flex items-baseline justify-between">
      <h3 class="text-xs font-semibold uppercase tracking-wide text-zinc-500">Session</h3>
      {#if running}<span class="text-[11px] text-zinc-500">Stop to edit</span>{/if}
    </div>

    <fieldset class="space-y-3" disabled={running}>
      <label class="block space-y-1">
        <span class="text-xs text-zinc-500">Pattern (1 = win, 0 = loss)</span>
        <input
          class="w-full rounded-md border border-zinc-300 bg-white px-2 py-1.5 font-mono tracking-widest dark:border-zinc-700 dark:bg-zinc-900"
          maxlength="20"
          bind:value={settings.pattern}
        />
        {#if fieldError("pattern")}<span class="text-xs text-red-500">{fieldError("pattern")}</span>{/if}
      </label>

      <label class="block space-y-1">
        <span class="text-xs text-zinc-500">Follower stake</span>
        <input
          type="number"
          step="0.01"
          min="0.35"
          class="w-full rounded-md border border-zinc-300 bg-white px-2 py-1.5 dark:border-zinc-700 dark:bg-zinc-900"
          bind:value={settings.stake.stake}
          disabled={settings.stake.followMasterStake}
        />
        {#if fieldError("stake.stake")}<span class="text-xs text-red-500">{fieldError("stake.stake")}</span>{/if}
      </label>

      <label class="flex items-center gap-2 text-sm">
        <input type="checkbox" bind:checked={settings.stake.followMasterStake} />
        Use the master's stake
      </label>

      <div class="space-y-1">
        <span class="text-xs text-zinc-500">Auto-stop (empty = off)</span>
        <div class="grid grid-cols-3 gap-2">
          {#each [["maxWins", "Wins"], ["maxLosses", "Losses"], ["maxTrades", "Trades"]] as [key, label] (key)}
            <input
              type="number"
              min="1"
              placeholder={label}
              class="rounded-md border border-zinc-300 bg-white px-2 py-1.5 text-sm dark:border-zinc-700 dark:bg-zinc-900"
              value={settings.limits[key as "maxWins"] ?? ""}
              oninput={(e) => (settings!.limits[key as "maxWins"] = optional(e.currentTarget.value))}
            />
          {/each}
        </div>
        <div class="grid grid-cols-2 gap-2">
          {#each [["takeProfit", "Take profit"], ["stopLoss", "Stop loss"]] as [key, label] (key)}
            <input
              type="number"
              step="0.01"
              min="0"
              placeholder={label}
              class="rounded-md border border-zinc-300 bg-white px-2 py-1.5 text-sm dark:border-zinc-700 dark:bg-zinc-900"
              value={settings.limits[key as "takeProfit"] ?? ""}
              oninput={(e) => (settings!.limits[key as "takeProfit"] = optional(e.currentTarget.value))}
            />
          {/each}
        </div>
        {#each fieldErrors.filter((e) => e.field.startsWith("limits.")) as e (e.field)}
          <span class="block text-xs text-red-500">{e.message}</span>
        {/each}
      </div>
    </fieldset>

    {#if error}<p class="text-xs text-red-500">{error}</p>{/if}
  </section>
{/if}
