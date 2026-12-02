<script lang="ts">
  import { openUrl } from "@tauri-apps/plugin-opener";
  import { connections } from "../lib/connections.svelte";
  import { form } from "../lib/settings.svelte";
  import TokenPanel from "./TokenPanel.svelte";

  const DONE_KEY = "onboarded";
  const TOKEN_HELP = "https://developers.deriv.com/docs/intro/authentication/";

  let dialog: HTMLDialogElement;
  let step = $state(1);

  const hasToken = $derived(step === 1 ? !!connections.master.maskedToken : !!connections.follower.maskedToken);

  export function openIfNeeded() {
    const missing = !connections.master.maskedToken || !connections.follower.maskedToken;
    if (missing && localStorage.getItem(DONE_KEY) !== "1") {
      step = connections.master.maskedToken ? 2 : 1;
      dialog.showModal();
    }
  }

  function finish() {
    localStorage.setItem(DONE_KEY, "1");
    dialog.close();
  }
</script>

<dialog
  bind:this={dialog}
  class="m-auto w-[30rem] rounded-lg border border-line bg-canvas p-6 text-ink shadow-2xl backdrop:bg-black/50"
  aria-labelledby="onboarding-title"
>
  <p class="hint">Step {step} of 3</p>
  {#if step === 1}
    <h2 id="onboarding-title" class="mt-1 text-lg font-semibold">Connect the master account</h2>
    <p class="mt-1 text-sm text-muted">The account whose results you watch. The app reads its trades and never trades on it.</p>
  {:else if step === 2}
    <h2 id="onboarding-title" class="mt-1 text-lg font-semibold">Connect the follower account</h2>
    <p class="mt-1 text-sm text-muted">The account that places one trade each time the pattern matches.</p>
  {:else}
    <h2 id="onboarding-title" class="mt-1 text-lg font-semibold">Set your pattern</h2>
    <p class="mt-1 text-sm text-muted">1 is a master win, 0 a loss. When the master's latest results end with this pattern, the follower copies its next trade.</p>
  {/if}

  <div class="mt-5">
    {#if step < 3}
      <TokenPanel role={step === 1 ? "master" : "follower"} />
      <p class="hint mt-3">
        Create a personal access token with the Trade scope in your Deriv dashboard.
        <button class="text-match hover:underline" onclick={() => openUrl(TOKEN_HELP)}>How to create a token</button>
      </p>
    {:else if form.settings}
      <input
        class="field text-lg font-semibold tracking-[0.3em]"
        maxlength="20"
        aria-label="Pattern"
        bind:value={form.settings.pattern}
      />
    {/if}
  </div>

  <div class="mt-6 flex justify-between">
    <button class="text-sm text-muted hover:text-ink" onclick={finish}>Skip setup</button>
    {#if step < 3}
      <button class="btn" disabled={!hasToken} onclick={() => step++}>Next</button>
    {:else}
      <button class="rounded-md bg-win px-4 py-1.5 text-sm font-semibold text-white" onclick={finish}>Done</button>
    {/if}
  </div>
</dialog>
