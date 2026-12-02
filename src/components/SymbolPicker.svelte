<script lang="ts">
  import { commands, type SymbolInfo } from "../lib/bindings";
  import { errorMessage } from "../lib/connections.svelte";

  let { selected = $bindable() }: { selected: string[] } = $props();

  let symbols = $state<SymbolInfo[]>([]);
  let open = $state(false);
  let query = $state("");
  let error = $state<string | null>(null);
  let loading = $state(false);

  const names = $derived(new Map(symbols.map((s) => [s.symbol, s.name])));
  const filtered = $derived.by(() => {
    const q = query.trim().toLowerCase();
    return q ? symbols.filter((s) => `${s.name} ${s.symbol} ${s.market}`.toLowerCase().includes(q)) : symbols;
  });
  const markets = $derived([...new Set(filtered.map((s) => s.market))]);

  async function show() {
    open = !open;
    if (!open || symbols.length) return;
    loading = true;
    error = null;
    try {
      symbols = await commands.activeSymbols();
    } catch (e) {
      error = errorMessage(e);
    } finally {
      loading = false;
    }
  }

  function toggle(symbol: string) {
    selected = selected.includes(symbol) ? selected.filter((s) => s !== symbol) : [...selected, symbol];
  }
</script>

<div class="space-y-2">
  <div class="flex items-center justify-between">
    <span class="text-sm">Symbols</span>
    <button type="button" class="text-sm text-match hover:underline" onclick={show}>
      {open ? "Done" : selected.length ? "Change" : "Choose"}
    </button>
  </div>

  {#if selected.length}
    <ul class="flex flex-wrap gap-1.5">
      {#each selected as symbol (symbol)}
        <li class="flex items-center gap-1 rounded bg-line/60 py-0.5 pr-1 pl-2 text-xs">
          {names.get(symbol) ?? symbol}
          <button type="button" class="rounded px-1 text-muted hover:text-ink" aria-label="Remove {symbol}" onclick={() => toggle(symbol)}>×</button>
        </li>
      {/each}
    </ul>
  {:else}
    <p class="hint">Every symbol the master trades is copied.</p>
  {/if}

  {#if open}
    <div class="rounded-md border border-line bg-raised">
      <input class="field rounded-b-none border-0 border-b" placeholder="Search symbols" bind:value={query} />
      <div class="max-h-64 overflow-y-auto p-2">
        {#if loading}
          <p class="hint p-2">Loading symbols from Deriv…</p>
        {:else if error}
          <p class="error p-2">{error}</p>
        {:else}
          {#each markets as market (market)}
            <p class="hint px-1 pt-2 pb-1 capitalize">{market.replaceAll("_", " ")}</p>
            {#each filtered.filter((s) => s.market === market) as s (s.symbol)}
              <label class="flex cursor-pointer items-center gap-2 rounded px-1 py-1 text-sm hover:bg-line/40">
                <input type="checkbox" checked={selected.includes(s.symbol)} onchange={() => toggle(s.symbol)} />
                <span class="truncate">{s.name || s.symbol}</span>
                {#if !s.open}<span class="hint ml-auto">closed</span>{/if}
              </label>
            {/each}
          {:else}
            <p class="hint p-2">No symbol matches “{query}”.</p>
          {/each}
        {/if}
      </div>
    </div>
  {/if}
</div>
