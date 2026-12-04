<script lang="ts">
  import type { TradeTypeGroup } from "../lib/bindings";
  import { engine } from "../lib/engine.svelte";
  import { fieldError, form, optionalNumber } from "../lib/settings.svelte";
  import Group from "./Group.svelte";
  import SymbolPicker from "./SymbolPicker.svelte";
  import TokenPanel from "./TokenPanel.svelte";

  const running = $derived(engine.snapshot.running);
  const s = $derived(form.settings);

  const tradeTypes: [TradeTypeGroup, string][] = [
    ["RF", "Rise/Fall"],
    ["DM", "Digit matches"],
    ["DD", "Digit differs"],
    ["OE", "Digit odd/even"],
    ["UO", "Digit over/under"],
    ["TNT", "Touch/No touch"],
  ];

  const limitFields = [
    ["maxWins", "Wins", "1"],
    ["maxLosses", "Losses", "1"],
    ["maxTrades", "Trades", "1"],
    ["takeProfit", "Take profit", "0.01"],
    ["stopLoss", "Stop loss", "0.01"],
  ] as const;

  /** The stake follows results (martingale or compound): one open trade at a time. Same condition as `StakeSettings::depends_on_results`. */
  const needsWaitFinish = $derived(
    !!s &&
      !s.stake.followMasterStake &&
      !s.stake.safeMode &&
      (s.stake.multiplier ?? 0) > 1 &&
      (s.stake.maxMartingale > 0 || s.stake.maxCompound > 0),
  );
  $effect(() => {
    if (s && needsWaitFinish && s.followMode !== "waitFinish") s.followMode = "waitFinish";
  });

  const followModes = [
    ["waitFinish", "Wait Finish"],
    ["justFollow", "Just Follow"],
  ] as const;

  function toggleType(group: TradeTypeGroup) {
    if (!s) return;
    const types = s.filter.tradeTypes;
    s.filter.tradeTypes = types.includes(group) ? types.filter((t) => t !== group) : [...types, group];
  }
</script>

<div class="px-4">
  <Group title="Accounts">
    <TokenPanel role="master" />
    <TokenPanel role="follower" />
  </Group>

  {#if s}
    {#if running}
      <p class="mt-3 rounded-[3px] border border-line bg-canvas px-3 py-2 text-sm text-muted">Stop the session to change settings.</p>
    {/if}

    <fieldset disabled={running} class="contents">
      <Group title="Pattern and stake">
        <div class="space-y-1">
          <div class="flex items-center gap-2">
            <label class="flex items-center gap-2 text-sm">
              <input type="checkbox" role="switch" bind:checked={s.patternEnabled} />
              Pattern
            </label>
            <details class="relative ml-auto">
              <summary
                class="flex size-5 cursor-pointer list-none items-center justify-center rounded-full border border-line text-xs text-muted select-none hover:text-ink"
                aria-label="About the pattern"
              >
                ?
              </summary>
              <p class="absolute right-0 z-10 mt-1 w-64 rounded-[3px] border border-line bg-raised p-3 text-xs text-ink shadow-[0_8px_20px_-6px_rgb(0_0_0/0.3)]">
                The pattern is matched against the end of the master's win/loss log (1 = win, 0 = loss). Use 000 to wait for three losses in a row.
              </p>
            </details>
          </div>
          <input
            class="field font-mono text-lg tracking-[0.3em] disabled:opacity-40"
            aria-label="Pattern"
            maxlength="20"
            spellcheck="false"
            autocomplete="off"
            inputmode="numeric"
            disabled={!s.patternEnabled}
            bind:value={s.pattern}
          />
          <span class={fieldError("pattern") ? "error" : "hint"}>
            {fieldError("pattern") ?? "1 = master win, 0 = master loss. Copies the master's next trade when its latest results end with this."}
          </span>
        </div>

        <div class="grid grid-cols-2 gap-3">
          <label class="block space-y-1">
            <span class="text-sm">Stake</span>
            <input class="field" type="number" step="0.01" min="0.35" bind:value={s.stake.stake} disabled={s.stake.followMasterStake} />
          </label>
          <label class="block space-y-1">
            <span class="text-sm">Max stake</span>
            <input class="field" type="number" step="0.01" min="0.35" bind:value={s.stake.maxStake} />
          </label>
        </div>
        {#if fieldError("stake.stake") ?? fieldError("stake.maxStake")}
          <p class="error">{fieldError("stake.stake") ?? fieldError("stake.maxStake")}</p>
        {/if}
        <label class="flex items-center gap-2 text-sm">
          <input type="checkbox" bind:checked={s.stake.followMasterStake} />
          Use the master's stake
        </label>
      </Group>

      <Group title="Follow mode">
        <div class="grid grid-cols-2 gap-1 rounded-[3px] border border-line bg-canvas p-0.5" role="group" aria-label="Follow mode">
          {#each followModes as [mode, label] (mode)}
            <button
              type="button"
              class="rounded-[2px] px-2 py-1 text-sm transition-colors disabled:opacity-40 {s.followMode === mode ? 'bg-raised font-semibold text-ink shadow-[0_1px_2px_rgb(0_0_0/0.12)]' : 'text-muted hover:text-ink'}"
              aria-pressed={s.followMode === mode}
              disabled={mode === "justFollow" && needsWaitFinish}
              onclick={() => (s.followMode = mode)}
            >
              {label}
            </button>
          {/each}
        </div>
        {#if s.followMode === "justFollow"}
          <label class="block space-y-1">
            <span class="text-sm">Max open trades</span>
            <input class="field" type="number" min="1" max="10" step="1" bind:value={s.maxOpenTrades} />
            {#if fieldError("maxOpenTrades")}<span class="error">{fieldError("maxOpenTrades")}</span>{/if}
          </label>
        {/if}
        {#if needsWaitFinish}
          <p class="hint">Martingale and compound need Wait Finish (one open trade).</p>
        {/if}
        {#if fieldError("followMode")}<p class="error">{fieldError("followMode")}</p>{/if}
      </Group>

      <Group title="Stake progression" open={false}>
        <label class="flex items-center gap-2 text-sm">
          <input type="checkbox" bind:checked={s.stake.safeMode} />
          Safe mode (fixed stake, no progression)
        </label>
        <div class="grid grid-cols-2 gap-3" class:opacity-50={s.stake.safeMode}>
          <label class="block space-y-1">
            <span class="text-sm">Multiplier</span>
            <input class="field" type="number" step="0.1" min="1" max="100" bind:value={s.stake.multiplier} />
          </label>
          <label class="block space-y-1">
            <span class="text-sm">Compound wins</span>
            <input class="field" type="number" min="0" max="50" bind:value={s.stake.maxCompound} />
          </label>
          <label class="block space-y-1">
            <span class="text-sm">Martingale after</span>
            <input class="field" type="number" min="1" max="50" bind:value={s.stake.martingaleAfter} />
          </label>
          <label class="block space-y-1">
            <span class="text-sm">Martingale steps</span>
            <input class="field" type="number" min="0" max="50" bind:value={s.stake.maxMartingale} />
          </label>
        </div>
        <label class="block space-y-1">
          <span class="text-sm">After the last martingale step loses</span>
          <select class="field" bind:value={s.stake.onMaxMartingale}>
            <option value="stop">Stop the session</option>
            <option value="continue">Keep the last stake</option>
          </select>
        </label>
        {#each form.fieldErrors.filter((e) => e.field.startsWith("stake.") && e.field !== "stake.stake" && e.field !== "stake.maxStake") as e (e.field)}
          <p class="error">{e.message}</p>
        {/each}
        <p class="hint">Martingale multiplies the stake after the follower loses in a row; compound after it wins in a row. Both need a multiplier above 1.</p>
      </Group>

      <Group title="Copy only" open={false}>
        <div class="space-y-1.5">
          <span class="text-sm">Trade types</span>
          <div class="grid grid-cols-2 gap-1">
            {#each tradeTypes as [group, label] (group)}
              <label class="flex items-center gap-2 text-sm">
                <input type="checkbox" checked={s.filter.tradeTypes.includes(group)} onchange={() => toggleType(group)} />
                {label}
              </label>
            {/each}
          </div>
          {#if !s.filter.tradeTypes.length}<p class="hint">Every copyable trade type is copied.</p>{/if}
        </div>
        <SymbolPicker bind:selected={s.filter.symbols} />
      </Group>

      <Group title="Auto-stop">
        <p class="hint">The follower stops at the first limit reached. Leave a box empty to turn it off.</p>
        <div class="grid grid-cols-3 gap-2">
          {#each limitFields.slice(0, 3) as [key, label, step] (key)}
            <label class="block space-y-1">
              <span class="text-sm">{label}</span>
              <input class="field" type="number" min={step} {step} value={s.limits[key] ?? ""} oninput={(e) => (s.limits[key] = optionalNumber(e.currentTarget.value))} />
            </label>
          {/each}
        </div>
        <div class="grid grid-cols-2 gap-2">
          {#each limitFields.slice(3) as [key, label, step] (key)}
            <label class="block space-y-1">
              <span class="text-sm">{label}</span>
              <input class="field" type="number" min="0" {step} value={s.limits[key] ?? ""} oninput={(e) => (s.limits[key] = optionalNumber(e.currentTarget.value))} />
            </label>
          {/each}
        </div>
        {#each form.fieldErrors.filter((e) => e.field.startsWith("limits.")) as e (e.field)}
          <p class="error">{e.message}</p>
        {/each}
      </Group>
    </fieldset>
  {/if}
</div>
