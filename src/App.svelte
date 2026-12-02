<script lang="ts">
  import CloseDialog from "./components/CloseDialog.svelte";
  import LogStrip from "./components/LogStrip.svelte";
  import MatchTable from "./components/MatchTable.svelte";
  import Onboarding from "./components/Onboarding.svelte";
  import SessionStatus from "./components/SessionStatus.svelte";
  import SettingsForm from "./components/SettingsForm.svelte";
  import TopBar from "./components/TopBar.svelte";
  import { watchConnections } from "./lib/connections.svelte";
  import { watchEngine } from "./lib/engine.svelte";
  import { form, loadSettings } from "./lib/settings.svelte";

  let topBar: TopBar;
  let onboarding: Onboarding;

  Promise.all([watchConnections(), watchEngine(), loadSettings()]).then(() => onboarding.openIfNeeded());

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

  <div class="flex min-h-0 flex-1">
    <aside class="w-[21rem] shrink-0 overflow-y-auto border-r border-line" aria-label="Settings">
      <SettingsForm />
      {#if form.error}<p class="error px-4 pb-4">{form.error}</p>{/if}
    </aside>

    <main class="flex min-w-0 flex-1 flex-col gap-8 overflow-y-auto px-8 py-7">
      <LogStrip />
      <SessionStatus />
      <section class="space-y-2" aria-labelledby="history-title">
        <h2 id="history-title" class="text-sm font-semibold">Copied trades</h2>
        <MatchTable />
      </section>
    </main>
  </div>
</div>

<Onboarding bind:this={onboarding} />
<CloseDialog />
