<script lang="ts">
  import type { ConnectionState } from "../lib/bindings";
  import { formatMoney } from "../lib/connections.svelte";

  let { connection }: { connection: ConnectionState } = $props();

  const dot: Record<ConnectionState["status"], string> = {
    connected: "bg-win",
    connecting: "bg-match animate-pulse",
    reconnecting: "bg-match animate-pulse",
    failed: "bg-loss",
    noToken: "bg-muted",
    noAccount: "bg-muted",
  };

  const label: Record<ConnectionState["status"], string> = {
    connected: "",
    connecting: "Connecting",
    reconnecting: "Reconnecting",
    failed: "Not connected",
    noToken: "No token",
    noAccount: "Choose an account",
  };
</script>

<div class="flex items-center gap-2.5 rounded-[3px] border border-line px-3 py-1.5 text-sm" title={connection.message ?? ""}>
  <span class="size-1.5 shrink-0 rounded-full {dot[connection.status]}"></span>
  <span class="font-medium">{connection.role === "master" ? "Master" : "Follower"}</span>
  {#if connection.isDemo != null}
    <span class="rounded-[2px] px-1.5 text-xs font-medium {connection.isDemo ? 'bg-line text-muted' : 'bg-loss/15 text-loss'}">
      {connection.isDemo ? "Demo" : "Real"}
    </span>
  {/if}
  {#if connection.status === "connected"}
    <span class="font-mono">{formatMoney(connection.balance, connection.currency)}</span>
  {:else}
    <span class="text-muted">{label[connection.status]}</span>
  {/if}
</div>
