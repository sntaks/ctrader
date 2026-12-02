<script lang="ts">
  import { commands, type AccountInfo, type Role } from "../lib/bindings";
  import { connections, errorMessage, formatMoney } from "../lib/connections.svelte";
  import { engine } from "../lib/engine.svelte";

  let { role }: { role: Role } = $props();

  const conn = $derived(connections[role]);
  const locked = $derived(engine.snapshot.running);
  const title = $derived(role === "master" ? "Master" : "Follower");
  let token = $state("");
  let accounts = $state<AccountInfo[]>([]);
  let busy = $state(false);
  let error = $state<string | null>(null);

  async function run(action: () => Promise<unknown>) {
    busy = true;
    error = null;
    try {
      await action();
    } catch (e) {
      error = errorMessage(e);
    } finally {
      busy = false;
    }
  }

  const save = () =>
    run(async () => {
      accounts = await commands.saveToken(role, token);
      loadedFor = connections[role].maskedToken ?? null;
      token = "";
    });

  const clear = () =>
    run(async () => {
      await commands.clearToken(role);
      accounts = [];
      loadedFor = null;
    });

  const select = (accountId: string) => run(() => commands.selectAccount(role, accountId));

  // The masked token the account list was loaded for: fetch once per token, never in a loop.
  let loadedFor: string | null = null;

  $effect(() => {
    const masked = conn.maskedToken;
    if (busy || !masked || masked === loadedFor) return;
    loadedFor = masked;
    commands.listAccounts(role).then((list) => (accounts = list)).catch((e) => (error = errorMessage(e)));
  });
</script>

<div class="space-y-2">
  <div class="flex items-baseline justify-between">
    <span class="text-sm">{title} token</span>
    {#if conn.maskedToken}
      <span class="flex items-center gap-2 text-xs text-muted">
        {conn.maskedToken}
        <button class="text-muted hover:text-loss disabled:opacity-50" onclick={clear} disabled={busy || locked}>Remove</button>
      </span>
    {/if}
  </div>

  {#if conn.maskedToken}
    <select
      class="field"
      aria-label="{title} account"
      value={conn.accountId ?? ""}
      onchange={(e) => select(e.currentTarget.value)}
      disabled={busy || locked || accounts.length === 0}
    >
      <option value="" disabled>Choose an account</option>
      {#each accounts as account (account.accountId)}
        <option value={account.accountId}>
          {account.isDemo == null ? "" : account.isDemo ? "Demo" : "Real"}
          {account.accountId} – {formatMoney(account.balance, account.currency)}
        </option>
      {/each}
    </select>
  {:else}
    <form class="flex gap-2" onsubmit={(e) => (e.preventDefault(), save())}>
      <input
        type="password"
        autocomplete="off"
        spellcheck="false"
        placeholder="Paste API token"
        aria-label="{title} API token"
        class="field min-w-0 flex-1"
        bind:value={token}
        disabled={locked}
      />
      <button class="btn" disabled={busy || locked || token.trim() === ""}>{busy ? "Checking…" : "Save"}</button>
    </form>
  {/if}

  {#if error ?? (conn.status === "failed" ? conn.message : null)}
    <p class="error">{error ?? conn.message}</p>
  {/if}
</div>
