<script lang="ts">
  import { commands } from "./lib/bindings";

  let version = $state("…");

  commands.appInfo().then((info) => (version = info.version));
</script>

<main class="flex h-full items-center justify-center">
  <p class="text-sm text-zinc-500">Deriv Copy Trader v{version}</p>
</main>
