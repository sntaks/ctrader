<script lang="ts">
  import type { ConnectionState } from "../lib/bindings";
  import { formatMoney } from "../lib/connections.svelte";

  let { connection }: { connection: ConnectionState } = $props();

  const dot: Record<ConnectionState["status"], string> = {
    connected: "bg-emerald-500",
    connecting: "bg-amber-400 animate-pulse",
    reconnecting: "bg-amber-400 animate-pulse",
    failed: "bg-red-500",
    noToken: "bg-zinc-400",
    noAccount: "bg-zinc-400",
  };

  const label: Record<ConnectionState["status"], string> = {
    connected: "Connected",
    connecting: "Connecting…",
    reconnecting: "Reconnecting…",
    failed: "Failed",
    noToken: "No token",
    noAccount: "Pick an account",
  };
</script>

<div
  class="flex items-center gap-3 rounded-lg border border-zinc-200 bg-white px-3 py-1.5 text-sm dark:border-zinc-800 dark:bg-zinc-900"
  title={connection.message ?? label[connection.status]}
>
  <span class="size-2 shrink-0 rounded-full {dot[connection.status]}"></span>
  <span class="font-medium capitalize">{connection.role}</span>
  {#if connection.accountId}
    <span class="font-mono text-xs text-zinc-500">{connection.accountId}</span>
  {/if}
  {#if connection.isDemo != null}
    <span
      class="rounded px-1.5 py-0.5 text-[10px] font-semibold uppercase {connection.isDemo
        ? 'bg-sky-500/15 text-sky-600 dark:text-sky-400'
        : 'bg-orange-500/15 text-orange-600 dark:text-orange-400'}"
    >
      {connection.isDemo ? "Demo" : "Real"}
    </span>
  {/if}
  {#if connection.status === "connected"}
    <span class="tabular-nums">{formatMoney(connection.balance, connection.currency)}</span>
  {:else}
    <span class="text-zinc-500">{label[connection.status]}</span>
  {/if}
</div>
