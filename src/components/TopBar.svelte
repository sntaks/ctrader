<script lang="ts">
  import logo from "../../src-tauri/icons/source.svg";
  import { connections } from "../lib/connections.svelte";
  import { engine, tradeInFlight } from "../lib/engine.svelte";
  import { form, toggleSession } from "../lib/settings.svelte";
  import { applyTheme, currentTheme } from "../lib/theme";
  import ConnectionChip from "./ConnectionChip.svelte";

  let theme = $state(currentTheme());
  let stopping = $state(false);

  const running = $derived(engine.snapshot.running);
  const ready = $derived(connections.master.status === "connected" && connections.follower.status === "connected");

  $effect(() => {
    if (!running) stopping = false;
  });

  const label = $derived(
    form.starting
      ? "Starting…"
      : stopping && tradeInFlight(engine.snapshot)
        ? "Finishing trade…"
        : running
          ? "Stop"
          : "Start",
  );

  export async function toggle() {
    if (!running && !ready) return;
    if (running) stopping = true;
    await toggleSession();
  }

  function switchTheme() {
    theme = theme === "dark" ? "light" : "dark";
    applyTheme(theme);
  }
</script>

<header class="flex items-center gap-3 border-b border-line bg-raised px-4 py-2.5">
  <h1 class="mr-auto flex items-center gap-2.5 text-[15px] font-semibold tracking-[-0.01em]">
    <img class="-m-0.5 size-7" src={logo} alt="" />
    Shadowtrade
  </h1>
  <ConnectionChip connection={connections.master} />
  <ConnectionChip connection={connections.follower} />
  <button
    class="rounded-[3px] p-2 text-muted transition-colors hover:bg-canvas hover:text-ink"
    aria-label={theme === "dark" ? "Use light mode" : "Use dark mode"}
    title={theme === "dark" ? "Light mode" : "Dark mode"}
    onclick={switchTheme}
  >
    {#if theme === "dark"}
      <svg class="size-4" viewBox="0 0 16 16" aria-hidden="true"><circle cx="8" cy="8" r="3.2" fill="currentColor" /><path d="M8 1v2M8 13v2M1 8h2M13 8h2M3 3l1.4 1.4M11.6 11.6L13 13M3 13l1.4-1.4M11.6 4.4L13 3" stroke="currentColor" stroke-width="1.3" /></svg>
    {:else}
      <svg class="size-4" viewBox="0 0 16 16" aria-hidden="true"><path d="M13.5 9.6A5.8 5.8 0 016.4 2.5a5.8 5.8 0 107.1 7.1z" fill="currentColor" /></svg>
    {/if}
  </button>
  <button
    class="min-w-28 rounded-[3px] px-5 py-2 text-sm font-semibold text-knockout transition-[filter] hover:brightness-110 disabled:opacity-40 disabled:hover:brightness-100
      {running ? 'bg-loss' : 'bg-match'}"
    disabled={(!running && !ready) || form.starting || (stopping && running)}
    title={!running && !ready ? "Connect both accounts first" : "Space"}
    onclick={toggle}
  >
    {label}
  </button>
</header>
