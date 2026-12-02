<script lang="ts">
  import { commands, type AccountInfo, type Role } from "../lib/bindings";
  import { connections, errorMessage, formatMoney } from "../lib/connections.svelte";

  let { role }: { role: Role } = $props();

  const conn = $derived(connections[role]);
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

<section class="space-y-2">
  <h3 class="text-xs font-semibold uppercase tracking-wide text-zinc-500">{role} token</h3>

  {#if conn.maskedToken}
    <div class="flex items-center justify-between rounded-md bg-zinc-100 px-3 py-2 text-sm dark:bg-zinc-900">
      <span class="font-mono">{conn.maskedToken}</span>
      <button class="text-xs text-zinc-500 hover:text-red-500 disabled:opacity-50" onclick={clear} disabled={busy}>
        Remove
      </button>
    </div>

    <select
      class="w-full rounded-md border border-zinc-300 bg-white px-2 py-1.5 text-sm dark:border-zinc-700 dark:bg-zinc-900"
      value={conn.accountId ?? ""}
      onchange={(e) => select(e.currentTarget.value)}
      disabled={busy || accounts.length === 0}
    >
      <option value="" disabled>Choose an account…</option>
      {#each accounts as account (account.accountId)}
        <option value={account.accountId}>
          {account.accountId}
          {account.isDemo == null ? "" : account.isDemo ? "· Demo" : "· Real"}
          · {formatMoney(account.balance, account.currency)}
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
        class="min-w-0 flex-1 rounded-md border border-zinc-300 bg-white px-2 py-1.5 text-sm dark:border-zinc-700 dark:bg-zinc-900"
        bind:value={token}
      />
      <button
        class="rounded-md bg-zinc-900 px-3 text-sm text-white disabled:opacity-50 dark:bg-zinc-100 dark:text-zinc-900"
        disabled={busy || token.trim() === ""}
      >
        {busy ? "Checking…" : "Save"}
      </button>
    </form>
  {/if}

  {#if error ?? (conn.status === "failed" ? conn.message : null)}
    <p class="text-xs text-red-500">{error ?? conn.message}</p>
  {/if}
</section>
