<script lang="ts">
  import CloseDialog from "./components/CloseDialog.svelte";
  import LogStrip from "./components/LogStrip.svelte";
  import MatchTable from "./components/MatchTable.svelte";
  import Onboarding from "./components/Onboarding.svelte";
  import SessionStatus from "./components/SessionStatus.svelte";
  import StopDialog from "./components/StopDialog.svelte";
  import SettingsForm from "./components/SettingsForm.svelte";
  import TopBar from "./components/TopBar.svelte";
  import { commands } from "./lib/bindings";
  import { errorMessage, watchConnections } from "./lib/connections.svelte";
  import { engine, watchEngine } from "./lib/engine.svelte";
  import { form, loadSettings } from "./lib/settings.svelte";

  let tab = $state<"trade" | "dashboard">("trade");
  let topBar: TopBar;
  let onboarding: Onboarding;

  Promise.all([watchConnections(), watchEngine(), loadSettings()]).then(() => onboarding.openIfNeeded());

  let exporting = $state(false);
  let exportNote = $state("");

  async function exportHistory() {
    exporting = true;
    exportNote = "";
    try {
      const count = await commands.exportCsv();
      if (count != null) exportNote = `Exported ${count} ${count === 1 ? "trade" : "trades"}.`;
    } catch (e) {
      exportNote = errorMessage(e);
    } finally {
      exporting = false;
    }
  }

  /** Space starts or stops, unless typing or a control has focus. */
  function onKeydown(event: KeyboardEvent) {
    const target = event.target as HTMLElement;
    const interactive = target.closest("input, textarea, select, button, summary, dialog, [contenteditable]");
    if (event.code === "Space" && !interactive && !event.repeat) {
      event.preventDefault();
      topBar.toggle();
    }
  }
</script>

<svelte:window onkeydown={onKeydown} />

<div class="flex h-full flex-col">
  <TopBar bind:this={topBar} />

  <nav class="flex gap-1 border-b border-line px-4" aria-label="Views">
    {#each [["trade", "Trade"], ["dashboard", "Dashboard"]] as const as [id, label] (id)}
      <button
        class="-mb-px border-b-2 px-3 py-2 text-sm {tab === id ? 'border-win font-semibold text-ink' : 'border-transparent text-muted hover:text-ink'}"
        aria-current={tab === id ? "page" : undefined}
        onclick={() => (tab = id)}
      >
        {label}
      </button>
    {/each}
  </nav>

  {#if tab === "trade"}
    <div class="flex min-h-0 flex-1">
      <aside class="w-[21rem] shrink-0 overflow-y-auto border-r border-line" aria-label="Settings">
        <SettingsForm />
        {#if form.error}<p class="error px-4 pb-4">{form.error}</p>{/if}
      </aside>

      <main class="flex min-w-0 flex-1 flex-col gap-8 overflow-y-auto px-8 py-7">
        <LogStrip />
        <SessionStatus />
        <section class="space-y-2" aria-labelledby="history-title">
          <div class="flex items-baseline gap-3">
            <h2 id="history-title" class="text-sm font-semibold">Copied trades</h2>
            <span class="ml-auto text-xs text-muted" role="status">{exportNote}</span>
            <button
              class="rounded-md border border-line px-3 py-1 text-xs hover:text-ink disabled:opacity-40"
              disabled={exporting || engine.matches.length === 0}
              onclick={exportHistory}
            >
              Export CSV
            </button>
          </div>
          <MatchTable />
        </section>
      </main>
    </div>
  {:else}
    <main class="min-w-0 flex-1 overflow-y-auto px-8 py-7">
      <h2 class="text-lg font-semibold">Dashboard</h2>
    </main>
  {/if}
</div>

<Onboarding bind:this={onboarding} />
<CloseDialog />
<StopDialog />
